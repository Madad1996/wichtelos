//! FAT32 read/write filesystem.
//!
//! Supports the common FAT32 feature set needed by `/disk`:
//!
//! * BPB parsing (512-byte sectors, one or more FATs, cluster heap),
//! * cluster chains with allocation/free (first-fit, wrapped allocator),
//! * directory entries, 8.3 names and VFAT long file names (read/write),
//! * create/read/write/truncate/unlink/mkdir/rename/fsync,
//! * a small write-back sector cache; `fsync` (and unmount) flush it.
//!
//! Not supported (returns `ENOTSUP`/`EINVAL`): FAT12/16, sector sizes other
//! than 512, exFAT, attributes/permissions beyond a fixed `0644`/`0755`,
//! timestamps (written as zero) and FSInfo free-count maintenance.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;

use crate::block::BlockDevice;
use crate::path;
use crate::support::{DirEntry, Errno, FileKind, FileStat, Fs, Inode, ROOT_INO, S_IFDIR, S_IFREG};

const SECTOR: usize = 512;
const DIR_ENTRY: usize = 32;
const ATTR_VOLUME: u8 = 0x08;
const ATTR_DIRECTORY: u8 = 0x10;
const ATTR_ARCHIVE: u8 = 0x20;
const ATTR_LFN: u8 = 0x0F;
const FAT_EOC: u32 = 0x0FFF_FFFF;
const FAT_EOC_MIN: u32 = 0x0FFF_FFF8;
const CACHE_SECTORS: usize = 256;

// ---------------------------------------------------------------------------
// BPB
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Bpb {
    sectors_per_cluster: u8,
    num_fats: u8,
    fat_size: u32,
    total_sectors: u32,
    root_cluster: u32,
    fat_start: u32,
    data_start: u32,
    cluster_count: u32,
}

impl Bpb {
    fn parse(sector: &[u8]) -> Result<Self, Errno> {
        if sector.len() < SECTOR {
            return Err(Errno::Inval);
        }
        let bytes_per_sector = u16::from_le_bytes([sector[11], sector[12]]);
        let sectors_per_cluster = sector[13];
        let reserved_sectors = u16::from_le_bytes([sector[14], sector[15]]);
        let num_fats = sector[16];
        let root_entries = u16::from_le_bytes([sector[17], sector[18]]);
        let total16 = u16::from_le_bytes([sector[19], sector[20]]);
        let fat16 = u16::from_le_bytes([sector[22], sector[23]]);
        let total32 = u32::from_le_bytes([sector[32], sector[33], sector[34], sector[35]]);
        let fat32 = u32::from_le_bytes([sector[36], sector[37], sector[38], sector[39]]);
        let root_cluster = u32::from_le_bytes([sector[44], sector[45], sector[46], sector[47]]);

        if bytes_per_sector != SECTOR as u16
            || sectors_per_cluster == 0
            || reserved_sectors == 0
            || num_fats == 0
            || fat16 != 0
            || root_entries != 0
        {
            return Err(Errno::Inval);
        }
        let total_sectors = if total16 != 0 {
            u32::from(total16)
        } else {
            total32
        };
        let fat_size = fat32;
        if fat_size == 0 || total_sectors == 0 || root_cluster < 2 {
            return Err(Errno::Inval);
        }
        let fat_start = u32::from(reserved_sectors);
        let data_start = fat_start
            .checked_add(num_fats as u32 * fat_size)
            .ok_or(Errno::Inval)?;
        if data_start >= total_sectors {
            return Err(Errno::Inval);
        }
        let cluster_count = (total_sectors - data_start) / u32::from(sectors_per_cluster);
        if cluster_count == 0 {
            return Err(Errno::Inval);
        }
        if sector[510] != 0x55 || sector[511] != 0xAA {
            return Err(Errno::Inval);
        }
        Ok(Self {
            sectors_per_cluster,
            num_fats,
            fat_size,
            total_sectors,
            root_cluster,
            fat_start,
            data_start,
            cluster_count,
        })
    }

    fn cluster_size(&self) -> usize {
        usize::from(self.sectors_per_cluster) * SECTOR
    }

    fn cluster_to_lba(&self, cluster: u32) -> Result<u64, Errno> {
        if cluster < 2 || cluster >= self.cluster_count + 2 {
            return Err(Errno::Inval);
        }
        let index = u64::from(cluster - 2) * u64::from(self.sectors_per_cluster);
        Ok(u64::from(self.data_start) + index)
    }

    fn max_cluster(&self) -> u32 {
        self.cluster_count + 1
    }
}

// ---------------------------------------------------------------------------
// In-memory inode table (FAT has no inode numbers on disk)
// ---------------------------------------------------------------------------

struct InodeTable {
    next_ino: Inode,
    paths: BTreeMap<String, Inode>,
    inos: BTreeMap<Inode, String>,
}

impl InodeTable {
    fn new() -> Self {
        let mut table = Self {
            next_ino: ROOT_INO + 1,
            paths: BTreeMap::new(),
            inos: BTreeMap::new(),
        };
        table.paths.insert(String::from("/"), ROOT_INO);
        table.inos.insert(ROOT_INO, String::from("/"));
        table
    }

    fn ino_for(&mut self, path: &str) -> Inode {
        if let Some(ino) = self.paths.get(path) {
            return *ino;
        }
        let ino = self.next_ino;
        self.next_ino = self.next_ino.wrapping_add(1).max(ROOT_INO + 1);
        self.paths.insert(path.to_string(), ino);
        self.inos.insert(ino, path.to_string());
        ino
    }

    fn path_for(&self, ino: Inode) -> Result<String, Errno> {
        self.inos.get(&ino).cloned().ok_or(Errno::NoEnt)
    }

    fn forget_prefix(&mut self, path: &str) {
        let prefix = alloc::format!("{path}/");
        let remove: Vec<String> = self
            .paths
            .keys()
            .filter(|candidate| candidate.as_str() == path || candidate.starts_with(&prefix))
            .cloned()
            .collect();
        for candidate in remove {
            if let Some(ino) = self.paths.remove(&candidate) {
                self.inos.remove(&ino);
            }
        }
    }

    fn rename_prefix(&mut self, from: &str, to: &str) {
        let prefix = alloc::format!("{from}/");
        let moves: Vec<(String, String, Inode)> = self
            .paths
            .iter()
            .filter(|(path, _)| path.as_str() == from || path.starts_with(&prefix))
            .map(|(path, ino)| {
                let new_path = if path == from {
                    to.to_string()
                } else {
                    alloc::format!("{to}/{}", &path[from.len() + 1..])
                };
                (path.clone(), new_path, *ino)
            })
            .collect();
        for (old, new, ino) in moves {
            self.paths.remove(&old);
            self.inos.insert(ino, new.clone());
            self.paths.insert(new, ino);
        }
    }
}

// ---------------------------------------------------------------------------
// On-disk directory entries
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct FatEntry {
    /// Display name (LFN when present, otherwise decoded 8.3).
    name: String,
    /// Raw 11-byte short name.
    short: [u8; 11],
    attr: u8,
    start_cluster: u32,
    size: u32,
    /// Index of the short entry in the directory buffer.
    index: usize,
    /// Number of preceding LFN entries that belong to this entry.
    lfn_count: usize,
}

impl FatEntry {
    fn is_dir(&self) -> bool {
        self.attr & ATTR_DIRECTORY != 0
    }

    fn mode(&self) -> u32 {
        if self.is_dir() {
            S_IFDIR | 0o755
        } else {
            S_IFREG | 0o644
        }
    }
}

struct Found {
    entry: FatEntry,
}

/// Low-level FAT32 state: device, BPB and sector cache.
struct FatState {
    dev: Box<dyn BlockDevice>,
    bpb: Bpb,
    cache: BTreeMap<u64, [u8; SECTOR]>,
    dirty: BTreeSet<u64>,
    next_free: u32,
}

impl FatState {
    fn new(mut dev: Box<dyn BlockDevice>) -> Result<Self, Errno> {
        if dev.sector_count() < 2 {
            return Err(Errno::NoDev);
        }
        let mut sector = [0u8; SECTOR];
        dev.read_sector(0, &mut sector)?;
        let bpb = Bpb::parse(&sector)?;
        if u64::from(bpb.total_sectors) > dev.sector_count() {
            return Err(Errno::Inval);
        }
        Ok(Self {
            dev,
            bpb,
            cache: BTreeMap::new(),
            dirty: BTreeSet::new(),
            next_free: 2,
        })
    }

    // -- sector cache ----------------------------------------------------

    fn read_sector(&mut self, lba: u64) -> Result<[u8; SECTOR], Errno> {
        if let Some(sector) = self.cache.get(&lba) {
            return Ok(*sector);
        }
        let mut sector = [0u8; SECTOR];
        self.dev.read_sector(lba, &mut sector)?;
        if self.cache.len() >= CACHE_SECTORS {
            self.flush()?;
            self.cache.clear();
        }
        self.cache.insert(lba, sector);
        Ok(sector)
    }

    fn write_sector(&mut self, lba: u64, sector: &[u8; SECTOR]) -> Result<(), Errno> {
        if self.cache.len() >= CACHE_SECTORS && !self.cache.contains_key(&lba) {
            self.flush()?;
            self.cache.clear();
        }
        self.cache.insert(lba, *sector);
        self.dirty.insert(lba);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Errno> {
        let dirty: Vec<u64> = self.dirty.iter().copied().collect();
        for lba in dirty {
            if let Some(sector) = self.cache.get(&lba) {
                let sector = *sector;
                self.dev.write_sector(lba, &sector)?;
            }
        }
        self.dirty.clear();
        self.dev.flush()
    }

    // -- FAT access ------------------------------------------------------

    fn fat_sector(&self, cluster: u32) -> u64 {
        let offset = u64::from(cluster) * 4;
        u64::from(self.bpb.fat_start) + offset / SECTOR as u64
    }

    fn fat_get(&mut self, cluster: u32) -> Result<u32, Errno> {
        let offset = (u64::from(cluster) * 4) as usize % SECTOR;
        let sector = self.read_sector(self.fat_sector(cluster))?;
        let value = u32::from_le_bytes([
            sector[offset],
            sector[offset + 1],
            sector[offset + 2],
            sector[offset + 3],
        ]);
        Ok(value & 0x0FFF_FFFF)
    }

    fn fat_set(&mut self, cluster: u32, value: u32) -> Result<(), Errno> {
        for copy in 0..u32::from(self.bpb.num_fats) {
            let lba = u64::from(self.bpb.fat_start)
                + u64::from(copy) * u64::from(self.bpb.fat_size)
                + (u64::from(cluster) * 4) / SECTOR as u64;
            let offset = (u64::from(cluster) * 4) as usize % SECTOR;
            let mut sector = self.read_sector(lba)?;
            let current = u32::from_le_bytes([
                sector[offset],
                sector[offset + 1],
                sector[offset + 2],
                sector[offset + 3],
            ]);
            let new = (current & 0xF000_0000) | (value & 0x0FFF_FFFF);
            sector[offset..offset + 4].copy_from_slice(&new.to_le_bytes());
            self.write_sector(lba, &sector)?;
        }
        Ok(())
    }

    // -- clusters --------------------------------------------------------

    fn read_cluster(&mut self, cluster: u32, out: &mut [u8]) -> Result<(), Errno> {
        let size = self.bpb.cluster_size();
        if out.len() < size {
            return Err(Errno::Inval);
        }
        let lba = self.bpb.cluster_to_lba(cluster)?;
        for index in 0..usize::from(self.bpb.sectors_per_cluster) {
            let sector = self.read_sector(lba + index as u64)?;
            out[index * SECTOR..(index + 1) * SECTOR].copy_from_slice(&sector);
        }
        Ok(())
    }

    fn write_cluster(&mut self, cluster: u32, data: &[u8]) -> Result<(), Errno> {
        let size = self.bpb.cluster_size();
        if data.len() < size {
            return Err(Errno::Inval);
        }
        let lba = self.bpb.cluster_to_lba(cluster)?;
        for index in 0..usize::from(self.bpb.sectors_per_cluster) {
            let start = index * SECTOR;
            let mut sector = [0u8; SECTOR];
            sector.copy_from_slice(&data[start..start + SECTOR]);
            self.write_sector(lba + index as u64, &sector)?;
        }
        Ok(())
    }

    fn zero_cluster(&mut self, cluster: u32) -> Result<(), Errno> {
        let size = self.bpb.cluster_size();
        let zeros = alloc::vec![0u8; size];
        self.write_cluster(cluster, &zeros)
    }

    fn chain(&mut self, start: u32) -> Result<Vec<u32>, Errno> {
        if start == 0 {
            return Ok(Vec::new());
        }
        let mut chain = Vec::new();
        let mut cluster = start;
        loop {
            if cluster < 2 || cluster > self.bpb.max_cluster() {
                return Err(Errno::Io);
            }
            if chain.len() > self.bpb.cluster_count as usize {
                return Err(Errno::Io); // cycle
            }
            chain.push(cluster);
            let next = self.fat_get(cluster)?;
            if next >= FAT_EOC_MIN {
                break;
            }
            if next == 0 || next == 0x0FFF_FFF7 {
                return Err(Errno::Io);
            }
            cluster = next;
        }
        Ok(chain)
    }

    fn free_chain(&mut self, start: u32) -> Result<(), Errno> {
        if start < 2 {
            return Ok(());
        }
        let chain = self.chain(start)?;
        for cluster in chain {
            self.fat_set(cluster, 0)?;
        }
        Ok(())
    }

    fn allocate_cluster(&mut self) -> Result<u32, Errno> {
        let max = self.bpb.max_cluster();
        let start = self.next_free.max(2);
        let mut cluster = start;
        loop {
            if cluster > max {
                cluster = 2;
            }
            if self.fat_get(cluster)? == 0 {
                self.fat_set(cluster, FAT_EOC)?;
                self.zero_cluster(cluster)?;
                self.next_free = cluster + 1;
                return Ok(cluster);
            }
            cluster += 1;
            if cluster == start {
                return Err(Errno::NoSpc);
            }
        }
    }

    /// Ensure the chain starting at `start` has at least `count` clusters;
    /// returns the (possibly new) start cluster.
    fn ensure_chain(&mut self, mut start: u32, count: usize) -> Result<u32, Errno> {
        if count == 0 {
            if start >= 2 {
                self.free_chain(start)?;
            }
            return Ok(0);
        }
        let mut chain = if start >= 2 {
            self.chain(start)?
        } else {
            Vec::new()
        };
        if chain.is_empty() {
            let first = self.allocate_cluster()?;
            chain.push(first);
            start = first;
        }
        while chain.len() < count {
            let cluster = self.allocate_cluster()?;
            let last = *chain.last().unwrap_or(&start);
            self.fat_set(last, cluster)?;
            chain.push(cluster);
        }
        Ok(start)
    }

    /// Free the tail of a chain beyond `keep` clusters.
    fn trim_chain(&mut self, start: u32, keep: usize) -> Result<(), Errno> {
        if start < 2 {
            return Ok(());
        }
        let chain = self.chain(start)?;
        for cluster in chain.iter().skip(keep) {
            self.fat_set(*cluster, 0)?;
        }
        if keep > 0 && keep < chain.len() {
            self.fat_set(chain[keep - 1], FAT_EOC)?;
        }
        if keep == 0 {
            self.fat_set(start, FAT_EOC)?;
            self.free_chain(start)?;
        }
        Ok(())
    }

    // -- directories -----------------------------------------------------

    fn read_dir_bytes(&mut self, dir_cluster: u32) -> Result<Vec<u8>, Errno> {
        let chain = self.chain(dir_cluster)?;
        let size = self.bpb.cluster_size();
        let mut out = alloc::vec![0u8; chain.len() * size];
        for (index, cluster) in chain.iter().enumerate() {
            self.read_cluster(*cluster, &mut out[index * size..(index + 1) * size])?;
        }
        Ok(out)
    }

    fn write_dir_bytes(&mut self, dir_cluster: u32, data: &[u8]) -> Result<(), Errno> {
        let chain = self.chain(dir_cluster)?;
        let size = self.bpb.cluster_size();
        if data.len() < chain.len() * size {
            return Err(Errno::Inval);
        }
        for (index, cluster) in chain.iter().enumerate() {
            self.write_cluster(*cluster, &data[index * size..(index + 1) * size])?;
        }
        Ok(())
    }

    fn extend_dir(&mut self, dir_cluster: u32) -> Result<(), Errno> {
        let chain = self.chain(dir_cluster)?;
        let last = *chain.last().ok_or(Errno::Io)?;
        let new = self.allocate_cluster()?;
        self.fat_set(last, new)?;
        Ok(())
    }

    // -- path resolution -------------------------------------------------

    fn root_found(&self) -> Found {
        Found {
            entry: FatEntry {
                name: String::from("/"),
                short: [b' '; 11],
                attr: ATTR_DIRECTORY,
                start_cluster: self.bpb.root_cluster,
                size: 0,
                index: 0,
                lfn_count: 0,
            },
        }
    }

    fn find_entry(&mut self, dir_cluster: u32, name: &str) -> Result<Option<FatEntry>, Errno> {
        let bytes = self.read_dir_bytes(dir_cluster)?;
        let entries = parse_dir(&bytes);
        Ok(entries.into_iter().find(|entry| {
            entry.name.eq_ignore_ascii_case(name)
                || short_name(&entry.short).eq_ignore_ascii_case(name)
        }))
    }

    fn resolve(&mut self, raw_path: &str) -> Result<Option<Found>, Errno> {
        let path = path::normalize(raw_path)?;
        if path == "/" {
            return Ok(Some(self.root_found()));
        }
        let components: Vec<&str> = path[1..].split('/').collect();
        let mut cluster = self.bpb.root_cluster;
        for (index, component) in components.iter().enumerate() {
            let Some(entry) = self.find_entry(cluster, component)? else {
                return Ok(None);
            };
            if index + 1 == components.len() {
                return Ok(Some(Found { entry }));
            }
            if !entry.is_dir() || entry.start_cluster < 2 {
                return Err(Errno::NotDir);
            }
            cluster = entry.start_cluster;
        }
        Ok(None)
    }

    fn parent_of(&mut self, path: &str) -> Result<(u32, String, String), Errno> {
        let path = path::normalize(path)?;
        if path == "/" {
            return Err(Errno::Inval);
        }
        let parent_path = path::parent(&path).ok_or(Errno::Inval)?;
        let name = path::file_name(&path).ok_or(Errno::Inval)?;
        let Some(parent) = self.resolve(parent_path)? else {
            return Err(Errno::NoEnt);
        };
        if !parent.entry.is_dir() {
            return Err(Errno::NotDir);
        }
        Ok((
            parent.entry.start_cluster,
            parent_path.to_string(),
            name.to_string(),
        ))
    }

    // -- directory entry mutation ---------------------------------------

    fn insert_entries(
        &mut self,
        dir_cluster: u32,
        entries: &[[u8; DIR_ENTRY]],
    ) -> Result<(), Errno> {
        let mut bytes = self.read_dir_bytes(dir_cluster)?;
        let need = entries.len();
        loop {
            let mut run = 0usize;
            let mut start = None;
            for index in 0..bytes.len() / DIR_ENTRY {
                if bytes[index * DIR_ENTRY] == 0 || bytes[index * DIR_ENTRY] == 0xE5 {
                    run += 1;
                    if run == need {
                        start = Some(index + 1 - need);
                        break;
                    }
                } else {
                    run = 0;
                }
            }
            if let Some(start) = start {
                for (offset, entry) in entries.iter().enumerate() {
                    let at = (start + offset) * DIR_ENTRY;
                    bytes[at..at + DIR_ENTRY].copy_from_slice(entry);
                }
                self.write_dir_bytes(dir_cluster, &bytes)?;
                return Ok(());
            }
            // No room: extend the directory and try again.
            self.extend_dir(dir_cluster)?;
            bytes = self.read_dir_bytes(dir_cluster)?;
        }
    }

    fn mark_deleted(&mut self, dir_cluster: u32, entry: &FatEntry) -> Result<(), Errno> {
        let mut bytes = self.read_dir_bytes(dir_cluster)?;
        let first = entry.index.saturating_sub(entry.lfn_count);
        for index in first..=entry.index {
            let at = index * DIR_ENTRY;
            if at < bytes.len() {
                bytes[at] = 0xE5;
            }
        }
        self.write_dir_bytes(dir_cluster, &bytes)
    }

    fn update_entry(&mut self, dir_cluster: u32, entry: &FatEntry) -> Result<(), Errno> {
        let mut bytes = self.read_dir_bytes(dir_cluster)?;
        let at = entry.index * DIR_ENTRY;
        if at + DIR_ENTRY > bytes.len() {
            return Err(Errno::Inval);
        }
        bytes[at + 20..at + 22]
            .copy_from_slice(&((entry.start_cluster >> 16) as u16).to_le_bytes());
        bytes[at + 26..at + 28].copy_from_slice(&(entry.start_cluster as u16).to_le_bytes());
        bytes[at + 28..at + 32].copy_from_slice(&entry.size.to_le_bytes());
        self.write_dir_bytes(dir_cluster, &bytes)
    }
}

// ---------------------------------------------------------------------------
// Names
// ---------------------------------------------------------------------------

fn short_name(short: &[u8; 11]) -> String {
    let mut name = String::new();
    for &byte in &short[..8] {
        if byte == b' ' || byte == 0 {
            break;
        }
        name.push(byte as char);
    }
    let mut ext = String::new();
    for &byte in &short[8..11] {
        if byte == b' ' || byte == 0 {
            break;
        }
        ext.push(byte as char);
    }
    if !ext.is_empty() {
        name.push('.');
        name.push_str(&ext);
    }
    name
}

fn valid_short_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'$' | b'%'
                | b'\''
                | b'-'
                | b'_'
                | b'@'
                | b'~'
                | b'!'
                | b'('
                | b')'
                | b'{'
                | b'}'
                | b'^'
                | b'#'
                | b'&'
        )
}

fn lfn_checksum(short: &[u8; 11]) -> u8 {
    let mut sum = 0u8;
    for &byte in short {
        sum = sum.rotate_right(1).wrapping_add(byte);
    }
    sum
}

/// Build the short name and the LFN entries for `name`.
fn build_name_entries(
    name: &str,
    existing: &[FatEntry],
) -> Result<([u8; 11], Vec<[u8; DIR_ENTRY]>), Errno> {
    let (base, ext) = match name.rsplit_once('.') {
        Some((base, ext)) if !base.is_empty() => (base, ext),
        _ => (name, ""),
    };
    let upper_base: Vec<u8> = base
        .bytes()
        .map(|byte| {
            if byte.is_ascii_lowercase() {
                byte - 32
            } else {
                byte
            }
        })
        .collect();
    let upper_ext: Vec<u8> = ext
        .bytes()
        .map(|byte| {
            if byte.is_ascii_lowercase() {
                byte - 32
            } else {
                byte
            }
        })
        .collect();

    let canonical = upper_base.len() <= 8
        && upper_ext.len() <= 3
        && upper_base.iter().all(|&byte| valid_short_char(byte))
        && upper_ext.iter().all(|&byte| valid_short_char(byte));
    let mut short = [b' '; 11];
    let mut generated = false;
    if canonical {
        for (index, &byte) in upper_base.iter().enumerate() {
            short[index] = byte;
        }
        for (index, &byte) in upper_ext.iter().enumerate() {
            short[8 + index] = byte;
        }
    } else {
        generated = true;
        let mut number = 1u32;
        loop {
            short = [b' '; 11];
            let base_len = upper_base.len().min(6);
            for index in 0..base_len {
                let byte = upper_base[index];
                short[index] = if valid_short_char(byte) { byte } else { b'_' };
            }
            let suffix = alloc::format!("~{number}");
            let mut at = base_len;
            for byte in suffix.bytes() {
                if at < 8 {
                    short[at] = byte;
                    at += 1;
                }
            }
            for (index, &byte) in upper_ext.iter().take(3).enumerate() {
                short[8 + index] = if valid_short_char(byte) { byte } else { b'_' };
            }
            let collision = existing
                .iter()
                .any(|entry| short_name(&entry.short).eq_ignore_ascii_case(&short_name(&short)));
            if !collision {
                break;
            }
            number += 1;
            if number > 9999 {
                return Err(Errno::Exists);
            }
        }
    }

    let short_text = short_name(&short);
    let needs_lfn = generated || name != short_text;
    let mut entries = Vec::new();
    if needs_lfn {
        let units: Vec<u16> = name.encode_utf16().collect();
        let count = units.len().div_ceil(13).max(1);
        if count > 20 {
            return Err(Errno::Inval);
        }
        let checksum = lfn_checksum(&short);
        for sequence in (1..=count).rev() {
            let mut entry = [0u8; DIR_ENTRY];
            let mut flags = sequence as u8;
            if sequence == count {
                flags |= 0x40;
            }
            entry[0] = flags;
            entry[11] = ATTR_LFN;
            entry[13] = checksum;
            entry[26..28].copy_from_slice(&0u16.to_le_bytes());
            let offsets = [1usize, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
            for (slot, &offset) in offsets.iter().enumerate() {
                let unit = (sequence - 1) * 13 + slot;
                let value = if unit < units.len() {
                    units[unit]
                } else if unit == units.len() {
                    0x0000
                } else {
                    0xFFFF
                };
                entry[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
            }
            entries.push(entry);
        }
    }

    let mut entry = [0u8; DIR_ENTRY];
    entry[..11].copy_from_slice(&short);
    entry[11] = ATTR_ARCHIVE;
    entries.push(entry);
    Ok((short, entries))
}

// ---------------------------------------------------------------------------
// Directory parsing (8.3 + LFN)
// ---------------------------------------------------------------------------

fn parse_dir(bytes: &[u8]) -> Vec<FatEntry> {
    let mut entries = Vec::new();
    let mut lfn_parts: Vec<(u8, [u16; 13])> = Vec::new();
    let mut lfn_checksum_value = 0u8;
    let mut lfn_valid = false;
    let mut index = 0usize;
    while index * DIR_ENTRY + DIR_ENTRY <= bytes.len() {
        let start = index * DIR_ENTRY;
        let raw = &bytes[start..start + DIR_ENTRY];
        let first = raw[0];
        let attr = raw[11];
        if first == 0x00 {
            break;
        }
        if first == 0xE5 {
            lfn_parts.clear();
            lfn_valid = false;
            index += 1;
            continue;
        }
        if attr & 0x3F == ATTR_LFN {
            let sequence = first & 0x1F;
            let last = first & 0x40 != 0;
            if last {
                lfn_parts.clear();
                lfn_valid = true;
                lfn_checksum_value = raw[13];
            }
            if lfn_valid {
                let offsets = [1usize, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
                let mut chars = [0u16; 13];
                for (slot, &offset) in offsets.iter().enumerate() {
                    chars[slot] = u16::from_le_bytes([raw[offset], raw[offset + 1]]);
                }
                lfn_parts.push((sequence, chars));
            }
            index += 1;
            continue;
        }

        if attr & ATTR_VOLUME != 0 {
            lfn_parts.clear();
            lfn_valid = false;
            index += 1;
            continue;
        }

        let mut short = [b' '; 11];
        short.copy_from_slice(&raw[..11]);
        let mut name = short_name(&short);
        let mut used_lfn = 0usize;
        if lfn_valid && lfn_checksum(&short) == lfn_checksum_value && !lfn_parts.is_empty() {
            let max = lfn_parts
                .iter()
                .map(|(sequence, _)| *sequence as usize)
                .max()
                .unwrap_or(0);
            let mut units = alloc::vec![0xFFFFu16; max * 13];
            for (sequence, chars) in &lfn_parts {
                let start = (*sequence as usize).saturating_sub(1) * 13;
                for (slot, &unit) in chars.iter().enumerate() {
                    if start + slot < units.len() {
                        units[start + slot] = unit;
                    }
                }
            }
            let end = units
                .iter()
                .position(|&unit| unit == 0x0000 || unit == 0xFFFF)
                .unwrap_or(units.len());
            units.truncate(end);
            let assembled: String = core::char::decode_utf16(units.iter().copied())
                .map(|result| result.unwrap_or('\u{FFFD}'))
                .collect();
            if !assembled.is_empty() {
                name = assembled;
            }
            used_lfn = lfn_parts.len();
        }
        lfn_parts.clear();
        lfn_valid = false;

        let start_cluster = (u32::from(u16::from_le_bytes([raw[20], raw[21]])) << 16)
            | u32::from(u16::from_le_bytes([raw[26], raw[27]]));
        let size = u32::from_le_bytes([raw[28], raw[29], raw[30], raw[31]]);
        entries.push(FatEntry {
            name,
            short,
            attr,
            start_cluster,
            size,
            index,
            lfn_count: used_lfn,
        });
        index += 1;
    }
    entries
}

// ---------------------------------------------------------------------------
// FatFs
// ---------------------------------------------------------------------------

/// FAT32 filesystem mounted from a [`BlockDevice`].
pub struct FatFs {
    state: RefCell<FatState>,
    inodes: RefCell<InodeTable>,
}

impl FatFs {
    /// Mount a FAT32 image; parses and validates the BPB.
    pub fn new(dev: Box<dyn BlockDevice>) -> Result<Self, Errno> {
        Ok(Self {
            state: RefCell::new(FatState::new(dev)?),
            inodes: RefCell::new(InodeTable::new()),
        })
    }

    /// Number of 512-byte sectors of the underlying device.
    pub fn sector_count(&self) -> u64 {
        self.state.borrow().dev.sector_count()
    }

    fn path_of(&self, ino: Inode) -> Result<String, Errno> {
        self.inodes.borrow().path_for(ino)
    }

    fn entry_of(&self, path: &str) -> Result<FatEntry, Errno> {
        let mut state = self.state.borrow_mut();
        state
            .resolve(path)?
            .map(|found| found.entry)
            .ok_or(Errno::NoEnt)
    }

    fn create_entry(&self, path: &str, directory: bool) -> Result<Inode, Errno> {
        let path = path::normalize(path)?;
        let mut state = self.state.borrow_mut();
        let (parent_cluster, _, name) = state.parent_of(&path).map_err(|_| Errno::Xdev)?;
        if state.resolve(&path).map_err(|_| Errno::Xdev)?.is_some() {
            return Err(Errno::Exists);
        }
        let dir_bytes = state
            .read_dir_bytes(parent_cluster)
            .map_err(|_| Errno::Pipe)?;
        let existing = parse_dir(&dir_bytes);
        let (short, mut entries) =
            build_name_entries(&name, &existing).map_err(|_| Errno::Range)?;
        let start_cluster = if directory {
            let cluster = state.allocate_cluster()?;
            // "." and ".." entries.
            let parent_value = if parent_cluster == state.bpb.root_cluster {
                0
            } else {
                parent_cluster
            };
            let size = state.bpb.cluster_size();
            let mut dir = alloc::vec![0u8; size];
            let mut dot = [0u8; DIR_ENTRY];
            dot[..11].copy_from_slice(b".          ");
            dot[11] = ATTR_DIRECTORY;
            dot[26..28].copy_from_slice(&(cluster as u16).to_le_bytes());
            dot[20..22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
            let mut dotdot = [0u8; DIR_ENTRY];
            dotdot[..11].copy_from_slice(b"..         ");
            dotdot[11] = ATTR_DIRECTORY;
            dotdot[26..28].copy_from_slice(&(parent_value as u16).to_le_bytes());
            dotdot[20..22].copy_from_slice(&((parent_value >> 16) as u16).to_le_bytes());
            dir[..DIR_ENTRY].copy_from_slice(&dot);
            dir[DIR_ENTRY..2 * DIR_ENTRY].copy_from_slice(&dotdot);
            state.write_cluster(cluster, &dir)?;
            cluster
        } else {
            0
        };

        // Set the directory attribute on the short entry (last element).
        let last = entries.last_mut().ok_or(Errno::Inval)?;
        last[11] = if directory {
            ATTR_DIRECTORY
        } else {
            ATTR_ARCHIVE
        };
        last[26..28].copy_from_slice(&(start_cluster as u16).to_le_bytes());
        last[20..22].copy_from_slice(&((start_cluster >> 16) as u16).to_le_bytes());
        last[28..32].copy_from_slice(&0u32.to_le_bytes());
        state
            .insert_entries(parent_cluster, &entries)
            .map_err(|_| Errno::Busy)?;
        drop(state);
        let _ = short;
        let mut inodes = self.inodes.borrow_mut();
        let ino = inodes.ino_for(&path);
        Ok(ino)
    }

    fn unlink_entry(&self, path: &str) -> Result<(), Errno> {
        let path = path::normalize(path)?;
        let mut state = self.state.borrow_mut();
        let Some(found) = state.resolve(&path)? else {
            return Err(Errno::NoEnt);
        };
        if path == "/" {
            return Err(Errno::Busy);
        }
        let entry = found.entry;
        let (parent_cluster, _, _) = state.parent_of(&path)?;
        if entry.is_dir() {
            let bytes = state.read_dir_bytes(entry.start_cluster)?;
            let has_children = parse_dir(&bytes)
                .into_iter()
                .any(|child| child.name != "." && child.name != "..");
            if has_children {
                return Err(Errno::Busy);
            }
        }
        state.free_chain(entry.start_cluster)?;
        state.mark_deleted(parent_cluster, &entry)?;
        drop(state);
        self.inodes.borrow_mut().forget_prefix(&path);
        Ok(())
    }
}

impl Drop for FatFs {
    fn drop(&mut self) {
        // Best effort: persist a dirty sector cache even if the caller forgot
        // to fsync/unmount. Errors cannot be reported from Drop.
        let _ = self.state.borrow_mut().flush();
    }
}

impl Fs for FatFs {
    fn lookup(&self, raw_path: &str) -> Result<Inode, Errno> {
        let path = path::normalize(raw_path)?;
        if path == "/" {
            return Ok(self.inodes.borrow_mut().ino_for("/"));
        }
        let mut state = self.state.borrow_mut();
        if state.resolve(&path)?.is_none() {
            return Err(Errno::NoEnt);
        }
        drop(state);
        Ok(self.inodes.borrow_mut().ino_for(&path))
    }

    fn read(&self, ino: Inode, off: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        let path = self.path_of(ino)?;
        let mut state = self.state.borrow_mut();
        let Some(found) = state.resolve(&path)? else {
            return Err(Errno::NoEnt);
        };
        if found.entry.is_dir() {
            return Err(Errno::IsDir);
        }
        let size = u64::from(found.entry.size);
        if off >= size || buf.is_empty() {
            return Ok(0);
        }
        let cluster_size = state.bpb.cluster_size();
        let chain = state.chain(found.entry.start_cluster)?;
        let mut written = 0usize;
        let mut position = off;
        let mut cluster_index = (position / cluster_size as u64) as usize;
        let mut cluster_data = alloc::vec![0u8; cluster_size];
        while written < buf.len() && position < size {
            if cluster_index >= chain.len() {
                break;
            }
            state.read_cluster(chain[cluster_index], &mut cluster_data)?;
            let in_cluster = (position as usize) % cluster_size;
            let available = cluster_size - in_cluster;
            let remaining = usize::try_from(size - position).unwrap_or(0);
            let count = available.min(buf.len() - written).min(remaining);
            buf[written..written + count]
                .copy_from_slice(&cluster_data[in_cluster..in_cluster + count]);
            written += count;
            position += count as u64;
            cluster_index += 1;
        }
        Ok(written)
    }

    fn stat(&self, ino: Inode) -> Result<FileStat, Errno> {
        let path = self.path_of(ino)?;
        if path == "/" {
            return Ok(FileStat {
                size: 0,
                mode: S_IFDIR | 0o755,
                ino,
                nlink: 2,
                is_dir: true,
            });
        }
        let entry = self.entry_of(&path)?;
        Ok(FileStat {
            size: u64::from(entry.size),
            mode: entry.mode(),
            ino,
            nlink: if entry.is_dir() { 2 } else { 1 },
            is_dir: entry.is_dir(),
        })
    }

    fn kind(&self, ino: Inode) -> Result<FileKind, Errno> {
        let path = self.path_of(ino)?;
        if path == "/" {
            return Ok(FileKind::Directory);
        }
        let entry = self.entry_of(&path)?;
        Ok(if entry.is_dir() {
            FileKind::Directory
        } else {
            FileKind::Regular
        })
    }

    fn entries(&self, ino: Inode) -> Result<Vec<DirEntry>, Errno> {
        let path = self.path_of(ino)?;
        let mut state = self.state.borrow_mut();
        let Some(found) = state.resolve(&path)? else {
            return Err(Errno::NoEnt);
        };
        if !found.entry.is_dir() {
            return Err(Errno::NotDir);
        }
        let bytes = state.read_dir_bytes(found.entry.start_cluster)?;
        let parsed = parse_dir(&bytes);
        let mut result = Vec::new();
        for entry in parsed {
            if entry.name == "." || entry.name == ".." {
                continue;
            }
            let child_path = if path == "/" {
                alloc::format!("/{}", entry.name)
            } else {
                alloc::format!("{path}/{}", entry.name)
            };
            let child_ino = self.inodes.borrow_mut().ino_for(&child_path);
            result.push(DirEntry {
                name: entry.name.clone(),
                ino: child_ino,
                kind: if entry.is_dir() {
                    FileKind::Directory
                } else {
                    FileKind::Regular
                },
                size: u64::from(entry.size),
            });
        }
        Ok(result)
    }

    fn write(&self, ino: Inode, off: u64, buf: &[u8]) -> Result<usize, Errno> {
        let path = self.path_of(ino)?;
        let mut state = self.state.borrow_mut();
        let Some(mut found) = state.resolve(&path)? else {
            return Err(Errno::NoEnt);
        };
        if found.entry.is_dir() {
            return Err(Errno::IsDir);
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let cluster_size = state.bpb.cluster_size();
        let old_size = u64::from(found.entry.size);
        let end = off.checked_add(buf.len() as u64).ok_or(Errno::Inval)?;
        let needed =
            usize::try_from(end.div_ceil(cluster_size as u64)).map_err(|_| Errno::Inval)?;
        let start = state.ensure_chain(found.entry.start_cluster, needed)?;
        found.entry.start_cluster = start;
        let chain = state.chain(start)?;

        // Zero the gap when writing beyond the current end.
        if off > old_size {
            state.zero_range(&chain, old_size, off)?;
        }

        let mut written = 0usize;
        let mut position = off;
        let mut cluster_data = alloc::vec![0u8; cluster_size];
        while written < buf.len() {
            let cluster_index = (position as usize) / cluster_size;
            if cluster_index >= chain.len() {
                return Err(Errno::NoSpc);
            }
            state.read_cluster(chain[cluster_index], &mut cluster_data)?;
            let in_cluster = (position as usize) % cluster_size;
            let count = (cluster_size - in_cluster).min(buf.len() - written);
            cluster_data[in_cluster..in_cluster + count]
                .copy_from_slice(&buf[written..written + count]);
            state.write_cluster(chain[cluster_index], &cluster_data)?;
            written += count;
            position += count as u64;
        }
        found.entry.size = u32::try_from(end).map_err(|_| Errno::NoSpc)?;
        let (parent_cluster, _, _) = state.parent_of(&path)?;
        state.update_entry(parent_cluster, &found.entry)?;
        Ok(buf.len())
    }

    fn truncate(&self, ino: Inode, size: u64) -> Result<(), Errno> {
        let path = self.path_of(ino)?;
        let mut state = self.state.borrow_mut();
        let Some(mut found) = state.resolve(&path)? else {
            return Err(Errno::NoEnt);
        };
        if found.entry.is_dir() {
            return Err(Errno::IsDir);
        }
        let cluster_size = state.bpb.cluster_size();
        let count =
            usize::try_from(size.div_ceil(cluster_size as u64)).map_err(|_| Errno::Inval)?;
        if count == 0 {
            state.free_chain(found.entry.start_cluster)?;
            found.entry.start_cluster = 0;
        } else {
            let start = state.ensure_chain(found.entry.start_cluster, count)?;
            state.trim_chain(start, count)?;
            found.entry.start_cluster = start;
        }
        found.entry.size = u32::try_from(size).map_err(|_| Errno::NoSpc)?;
        let (parent_cluster, _, _) = state.parent_of(&path)?;
        state.update_entry(parent_cluster, &found.entry)?;
        Ok(())
    }

    fn create(&self, path: &str, _mode: u32) -> Result<Inode, Errno> {
        self.create_entry(path, false)
    }

    fn mkdir(&self, path: &str, _mode: u32) -> Result<Inode, Errno> {
        self.create_entry(path, true)
    }

    fn unlink(&self, path: &str) -> Result<(), Errno> {
        self.unlink_entry(path)
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), Errno> {
        let from = path::normalize(from)?;
        let to = path::normalize(to)?;
        if from == to {
            return Ok(());
        }
        let mut state = self.state.borrow_mut();
        let Some(source) = state.resolve(&from)? else {
            return Err(Errno::NoEnt);
        };
        let source_entry = source.entry;
        if source_entry.is_dir() && to.starts_with(&alloc::format!("{from}/")) {
            return Err(Errno::Inval);
        }
        let (from_parent, _, _) = state.parent_of(&from)?;
        if state.resolve(&to)?.is_some() {
            // Replace a regular file; directories must be empty or absent.
            let existing = state.resolve(&to)?.map(|found| found.entry);
            if let Some(existing) = existing {
                if existing.is_dir() {
                    return Err(Errno::Exists);
                }
                let (to_parent, _, _) = state.parent_of(&to)?;
                state.free_chain(existing.start_cluster)?;
                state.mark_deleted(to_parent, &existing)?;
            }
        }
        let (to_parent, _, to_name) = state.parent_of(&to)?;
        let to_bytes = state.read_dir_bytes(to_parent)?;
        let to_entries = parse_dir(&to_bytes);
        let (_short, mut new_entries) = build_name_entries(&to_name, &to_entries)?;
        let last = new_entries.last_mut().ok_or(Errno::Inval)?;
        last[11] = source_entry.attr;
        last[26..28].copy_from_slice(&(source_entry.start_cluster as u16).to_le_bytes());
        last[20..22].copy_from_slice(&((source_entry.start_cluster >> 16) as u16).to_le_bytes());
        last[28..32].copy_from_slice(&source_entry.size.to_le_bytes());
        state.insert_entries(to_parent, &new_entries)?;
        state.mark_deleted(from_parent, &source_entry)?;
        if source_entry.is_dir() && source_entry.start_cluster >= 2 {
            // Update ".." in the moved directory.
            let mut dir = state.read_cluster_bytes(source_entry.start_cluster)?;
            let parent_value = if to_parent == state.bpb.root_cluster {
                0
            } else {
                to_parent
            };
            if dir.len() >= 2 * DIR_ENTRY {
                dir[DIR_ENTRY + 26..DIR_ENTRY + 28]
                    .copy_from_slice(&(parent_value as u16).to_le_bytes());
                dir[DIR_ENTRY + 20..DIR_ENTRY + 22]
                    .copy_from_slice(&((parent_value >> 16) as u16).to_le_bytes());
                state.write_cluster(source_entry.start_cluster, &dir)?;
            }
        }
        drop(state);
        {
            let mut inodes = self.inodes.borrow_mut();
            inodes.forget_prefix(&to);
            inodes.rename_prefix(&from, &to);
        }
        Ok(())
    }

    fn fsync(&self, _ino: Inode) -> Result<(), Errno> {
        self.state.borrow_mut().flush()
    }

    fn is_writable(&self) -> bool {
        true
    }
}

impl FatState {
    fn read_cluster_bytes(&mut self, cluster: u32) -> Result<Vec<u8>, Errno> {
        let size = self.bpb.cluster_size();
        let mut data = alloc::vec![0u8; size];
        self.read_cluster(cluster, &mut data)?;
        Ok(data)
    }

    fn zero_range(&mut self, chain: &[u32], start: u64, end: u64) -> Result<(), Errno> {
        if end <= start || chain.is_empty() {
            return Ok(());
        }
        let cluster_size = self.bpb.cluster_size();
        let mut data = alloc::vec![0u8; cluster_size];
        let mut position = start;
        while position < end {
            let cluster_index = (position as usize) / cluster_size;
            if cluster_index >= chain.len() {
                break;
            }
            self.read_cluster(chain[cluster_index], &mut data)?;
            let in_cluster = (position as usize) % cluster_size;
            let count = (cluster_size - in_cluster).min((end - position) as usize);
            data[in_cluster..in_cluster + count].fill(0);
            self.write_cluster(chain[cluster_index], &data)?;
            position += count as u64;
        }
        Ok(())
    }
}
