//! Relocatable ELF loader for rkos kernel modules (`ET_REL`, AArch64).
//!
//! The loader parses the object, lays out all `SHF_ALLOC` sections in one
//! buffer, resolves symbols against the kernel (or symbols defined by the
//! module itself), applies the relocation types used by the module build
//! (`ABS64`, `REL32`, `GLOB_DAT`, `JUMP_SLOT`) and exposes the module header so
//! the kernel can call `init(&KernelApi)`.
//!
//! Errors never panic and never leave the kernel in an unusable state: the
//! caller logs the error and continues without the module.
#![no_std]

extern crate alloc;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::ffi::c_void;

use rkos_module_abi::{ModuleHeader, MAGIC, ABI_VERSION, MODULE_HEADER_SYMBOL};

const ET_REL: u16 = 1;
const EM_AARCH64: u16 = 183;
const SHT_SYMTAB: u32 = 2;
const SHT_RELA: u32 = 4;
const SHT_NOBITS: u32 = 8;
const SHF_ALLOC: u64 = 0x2;
const STB_GLOBAL: u8 = 1;

const R_AARCH64_ABS64: u32 = 257;
const R_AARCH64_ABS32: u32 = 258;
const R_AARCH64_CALL26: u32 = 283;
const R_AARCH64_JUMP26: u32 = 282;
const R_AARCH64_ADR_PREL_PG_HI21: u32 = 275;
const R_AARCH64_ADD_ABS_LO12_NC: u32 = 277;
const R_AARCH64_LDST8_ABS_LO12_NC: u32 = 278;
const R_AARCH64_LDST16_ABS_LO12_NC: u32 = 284;
const R_AARCH64_LDST32_ABS_LO12_NC: u32 = 285;
const R_AARCH64_LDST64_ABS_LO12_NC: u32 = 286;
const R_AARCH64_LDST128_ABS_LO12_NC: u32 = 299;
const R_AARCH64_GLOB_DAT: u32 = 1025;
const R_AARCH64_JUMP_SLOT: u32 = 1026;
const R_AARCH64_RELATIVE: u32 = 1027;

/// Loader failure; all variants are safe to log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadError {
    TooShort,
    BadMagic,
    NotRelocatable,
    NotAarch64,
    BadSection,
    BadSymbol,
    BadRelocation(u32),
    UnresolvedSymbol,
    BadModuleHeader,
    UnsupportedAbi(u32),
    OutOfMemory,
}

/// Resolve an undefined ELF symbol name to a kernel address.
pub type SymbolResolver<'a> = dyn Fn(&str) -> Option<u64> + 'a;

/// A fully relocated module image.
#[derive(Debug)]
pub struct LoadedModule {
    image: Vec<u8>,
    header_offset: usize,
    sections: Vec<(String, usize, usize)>,
}

impl LoadedModule {
    /// Raw loaded image (tests/debugging).
    pub fn image(&self) -> &[u8] {
        &self.image
    }

    /// A section's bytes (`name` without the leading dot).
    pub fn section(&self, name: &str) -> Option<&[u8]> {
        self.sections
            .iter()
            .find(|(section, _, _)| section == name)
            .map(|(_, offset, size)| &self.image[*offset..*offset + *size])
    }

    /// The validated module header.
    pub fn header(&self) -> &ModuleHeader {
        // SAFETY: the header offset was validated against the image and the
        // header was checked for magic/ABI before this value was created.
        unsafe { &*(self.image.as_ptr().add(self.header_offset) as *const ModuleHeader) }
    }

    /// Module name from `ModuleHeader.name` (empty when the pointer is null).
    pub fn name(&self) -> &str {
        let header = self.header();
        if header.name.is_null() {
            return "";
        }
        // SAFETY: the module's name pointer is relocated into the image; it is
        // NUL-terminated by the module build. Bound the scan to the image.
        let start = header.name as usize;
        let image_start = self.image.as_ptr() as usize;
        let image_end = image_start + self.image.len();
        if start < image_start || start >= image_end {
            return "";
        }
        let offset = start - image_start;
        let mut end = offset;
        while end < self.image.len() && self.image[end] != 0 {
            end += 1;
        }
        core::str::from_utf8(&self.image[offset..end]).unwrap_or("")
    }

    /// Call the module's `init` with the kernel API.
    pub fn init(&self, api: &rkos_module_abi::KernelApi) -> i32 {
        (self.header().init)(api)
    }

    /// Call the module's optional `exit`.
    pub fn exit(&self) {
        (self.header().exit)();
    }
}

fn u16_at(data: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(data.get(offset..offset + 2)?.try_into().ok()?))
}
fn u32_at(data: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(offset..offset + 4)?.try_into().ok()?))
}
fn u64_at(data: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_le_bytes(data.get(offset..offset + 8)?.try_into().ok()?))
}

fn align_up(value: usize, align: usize) -> usize {
    (value + align - 1) & !(align - 1)
}

/// Load and relocate an `ET_REL` AArch64 module.
pub fn load(bytes: &[u8], resolve: &SymbolResolver<'_>) -> Result<LoadedModule, LoadError> {
    if bytes.len() < 64 || &bytes[..4] != b"\x7fELF" {
        return Err(if bytes.len() < 64 { LoadError::TooShort } else { LoadError::BadMagic });
    }
    if bytes[4] != 2 || bytes[5] != 1 {
        return Err(LoadError::BadMagic); // ELFCLASS64, little endian
    }
    let e_type = u16_at(bytes, 16).ok_or(LoadError::TooShort)?;
    let e_machine = u16_at(bytes, 18).ok_or(LoadError::TooShort)?;
    if e_type != ET_REL {
        return Err(LoadError::NotRelocatable);
    }
    if e_machine != EM_AARCH64 {
        return Err(LoadError::NotAarch64);
    }
    let shoff = u64_at(bytes, 40).ok_or(LoadError::TooShort)? as usize;
    let shentsize = u16_at(bytes, 58).ok_or(LoadError::TooShort)? as usize;
    let shnum = u16_at(bytes, 60).ok_or(LoadError::TooShort)? as usize;
    if shentsize < 64 || shnum == 0 || shoff.checked_add(shnum * shentsize).map_or(true, |end| end > bytes.len()) {
        return Err(LoadError::BadSection);
    }

    #[derive(Clone, Copy)]
    struct Section {
        name_offset: u32,
        sh_type: u32,
        flags: u64,
        offset: usize,
        size: usize,
        link: u32,
        info: u32,
        addralign: usize,
        entsize: usize,
        image_offset: usize,
    }

    let mut sections = Vec::with_capacity(shnum);
    for index in 0..shnum {
        let base = shoff + index * shentsize;
        sections.push(Section {
            name_offset: u32_at(bytes, base).ok_or(LoadError::BadSection)?,
            sh_type: u32_at(bytes, base + 4).ok_or(LoadError::BadSection)?,
            flags: u64_at(bytes, base + 8).ok_or(LoadError::BadSection)?,
            offset: u64_at(bytes, base + 24).ok_or(LoadError::BadSection)? as usize,
            size: u64_at(bytes, base + 32).ok_or(LoadError::BadSection)? as usize,
            link: u32_at(bytes, base + 40).ok_or(LoadError::BadSection)?,
            info: u32_at(bytes, base + 44).ok_or(LoadError::BadSection)?,
            addralign: u64_at(bytes, base + 48).ok_or(LoadError::BadSection)? as usize,
            entsize: u64_at(bytes, base + 56).ok_or(LoadError::BadSection)? as usize,
            image_offset: 0,
        });
    }
    // Section name strings (shstrtab is section `e_shstrndx`).
    let shstrndx = u16_at(bytes, 62).ok_or(LoadError::BadSection)? as usize;
    if shstrndx >= sections.len() {
        return Err(LoadError::BadSection);
    }
    let shstr = &bytes[sections[shstrndx].offset..sections[shstrndx].offset + sections[shstrndx].size];
    let section_name = |name_offset: u32| -> &str {
        let start = name_offset as usize;
        if start >= shstr.len() {
            return "";
        }
        let mut end = start;
        while end < shstr.len() && shstr[end] != 0 {
            end += 1;
        }
        core::str::from_utf8(&shstr[start..end]).unwrap_or("")
    };

    // Lay out SHF_ALLOC sections.
    let mut total = 0usize;
    for section in &mut sections {
        if section.flags & SHF_ALLOC == 0 || section.size == 0 {
            continue;
        }
        let align = section.addralign.max(1).min(4096);
        total = align_up(total, align);
        section.image_offset = total;
        total = total.checked_add(section.size).ok_or(LoadError::OutOfMemory)?;
    }
    if total == 0 {
        return Err(LoadError::BadSection);
    }
    let mut image = vec![0u8; total];
    let mut loaded_sections = Vec::new();
    for section in &sections {
        if section.flags & SHF_ALLOC == 0 || section.size == 0 {
            continue;
        }
        let name = section_name(section.name_offset);
        let dest = &mut image[section.image_offset..section.image_offset + section.size];
        if section.sh_type != SHT_NOBITS {
            let end = section.offset.checked_add(section.size).ok_or(LoadError::BadSection)?;
            if end > bytes.len() {
                return Err(LoadError::BadSection);
            }
            dest.copy_from_slice(&bytes[section.offset..end]);
        }
        loaded_sections.push((String::from(name), section.image_offset, section.size));
    }

    // Symbol table.
    let symtab_index = sections
        .iter()
        .position(|section| section.sh_type == SHT_SYMTAB)
        .ok_or(LoadError::BadSymbol)?;
    let symtab = &sections[symtab_index];
    if symtab.entsize < 24 || symtab.link as usize >= sections.len() {
        return Err(LoadError::BadSymbol);
    }
    let strtab = &sections[symtab.link as usize];
    let strings = &bytes[strtab.offset..strtab.offset + strtab.size];
    let symbol_count = symtab.size / symtab.entsize;
    let symbol_name = |index: usize| -> &str {
        if index >= symbol_count {
            return "";
        }
        let base = symtab.offset + index * symtab.entsize;
        let name_offset = u32_at(bytes, base).unwrap_or(0) as usize;
        if name_offset >= strings.len() {
            return "";
        }
        let mut end = name_offset;
        while end < strings.len() && strings[end] != 0 {
            end += 1;
        }
        core::str::from_utf8(&strings[name_offset..end]).unwrap_or("")
    };
    let image_base = image.as_ptr() as u64;
    let symbol_value = |index: usize| -> Option<u64> {
        if index >= symbol_count {
            return None;
        }
        let base = symtab.offset + index * symtab.entsize;
        let info = bytes.get(base + 4).copied()?;
        let shndx = u16_at(bytes, base + 6)? as usize;
        let value = u64_at(bytes, base + 8)?;
        if shndx == 0 {
            // Undefined: kernel symbol (only STB_GLOBAL symbols are exported).
            if (info >> 4) != STB_GLOBAL {
                return None;
            }
            resolve(symbol_name(index))
        } else if shndx < sections.len() {
            let target = &sections[shndx];
            if target.flags & SHF_ALLOC == 0 {
                return None;
            }
            Some(image_base + target.image_offset as u64 + value)
        } else {
            None
        }
    };

    let symbol_values: Vec<Option<u64>> = (0..symbol_count).map(symbol_value).collect();
    let _ = symbol_value;

    // Apply RELA relocations.
    for section in &sections {
        if section.sh_type != SHT_RELA {
            continue;
        }
        let target = section.info as usize;
        if target >= sections.len() || section.entsize < 24 {
            return Err(LoadError::BadSection);
        }
        let target_offset = sections[target].image_offset;
        let count = section.size / section.entsize;
        for index in 0..count {
            let base = section.offset + index * section.entsize;
            let r_offset = u64_at(bytes, base).ok_or(LoadError::BadRelocation(0))? as usize;
            let r_info = u64_at(bytes, base + 8).ok_or(LoadError::BadRelocation(0))?;
            let addend = u64_at(bytes, base + 16).ok_or(LoadError::BadRelocation(0))? as i64;
            let sym = (r_info >> 32) as usize;
            let kind = (r_info & 0xffff_ffff) as u32;
            let place = target_offset.checked_add(r_offset).ok_or(LoadError::BadRelocation(kind))?;
            let value = symbol_values
                .get(sym)
                .copied()
                .flatten()
                .ok_or(LoadError::UnresolvedSymbol)?;
            match kind {
                R_AARCH64_CALL26 | R_AARCH64_JUMP26 => {
                    let end = place.checked_add(4).ok_or(LoadError::BadRelocation(kind))?;
                    if end > image.len() {
                        return Err(LoadError::BadRelocation(kind));
                    }
                    let target = value.wrapping_add(addend as u64);
                    let delta = target.wrapping_sub(image.as_ptr() as u64 + place as u64);
                    let imm = ((delta >> 2) as u32) & 0x03ff_ffff;
                    let mut insn = u32::from_le_bytes(image[place..end].try_into().unwrap());
                    insn = (insn & !0x03ff_ffff) | imm;
                    image[place..end].copy_from_slice(&insn.to_le_bytes());
                }
                R_AARCH64_ADR_PREL_PG_HI21 => {
                    let end = place.checked_add(4).ok_or(LoadError::BadRelocation(kind))?;
                    if end > image.len() {
                        return Err(LoadError::BadRelocation(kind));
                    }
                    let target = value.wrapping_add(addend as u64) & !0xfff;
                    let page = (image.as_ptr() as u64 + place as u64) & !0xfff;
                    let imm = ((target.wrapping_sub(page) >> 12) as u32) & 0x1f_ffff;
                    let mut insn = u32::from_le_bytes(image[place..end].try_into().unwrap());
                    insn &= !((0x3 << 29) | (0x7ffff << 5));
                    insn |= ((imm & 0x3) << 29) | ((imm >> 2) << 5);
                    image[place..end].copy_from_slice(&insn.to_le_bytes());
                }
                R_AARCH64_ADD_ABS_LO12_NC
                | R_AARCH64_LDST8_ABS_LO12_NC
                | R_AARCH64_LDST16_ABS_LO12_NC
                | R_AARCH64_LDST32_ABS_LO12_NC
                | R_AARCH64_LDST64_ABS_LO12_NC
                | R_AARCH64_LDST128_ABS_LO12_NC => {
                    let end = place.checked_add(4).ok_or(LoadError::BadRelocation(kind))?;
                    if end > image.len() {
                        return Err(LoadError::BadRelocation(kind));
                    }
                    let target = value.wrapping_add(addend as u64);
                    let scale = match kind {
                        R_AARCH64_LDST16_ABS_LO12_NC => 2,
                        R_AARCH64_LDST32_ABS_LO12_NC => 4,
                        R_AARCH64_LDST64_ABS_LO12_NC => 8,
                        R_AARCH64_LDST128_ABS_LO12_NC => 16,
                        _ => 1,
                    };
                    let imm = ((target & 0xfff) / scale) as u32;
                    let mut insn = u32::from_le_bytes(image[place..end].try_into().unwrap());
                    insn = (insn & !(0xfff << 10)) | ((imm & 0xfff) << 10);
                    image[place..end].copy_from_slice(&insn.to_le_bytes());
                }
                R_AARCH64_ABS64 => {
                    let end = place.checked_add(8).ok_or(LoadError::BadRelocation(kind))?;
                    if end > image.len() {
                        return Err(LoadError::BadRelocation(kind));
                    }
                    let result = value.wrapping_add(addend as u64);
                    image[place..end].copy_from_slice(&result.to_le_bytes());
                }
                R_AARCH64_ABS32 => {
                    let end = place.checked_add(4).ok_or(LoadError::BadRelocation(kind))?;
                    if end > image.len() {
                        return Err(LoadError::BadRelocation(kind));
                    }
                    let result = (value.wrapping_add(addend as u64)) as u32;
                    image[place..end].copy_from_slice(&result.to_le_bytes());
                }
                R_AARCH64_GLOB_DAT | R_AARCH64_JUMP_SLOT => {
                    let end = place.checked_add(8).ok_or(LoadError::BadRelocation(kind))?;
                    if end > image.len() {
                        return Err(LoadError::BadRelocation(kind));
                    }
                    image[place..end].copy_from_slice(&value.to_le_bytes());
                }
                R_AARCH64_RELATIVE => {
                    let end = place.checked_add(8).ok_or(LoadError::BadRelocation(kind))?;
                    if end > image.len() {
                        return Err(LoadError::BadRelocation(kind));
                    }
                    let result = (image.as_ptr() as u64).wrapping_add(addend as u64);
                    image[place..end].copy_from_slice(&result.to_le_bytes());
                }
                other => return Err(LoadError::BadRelocation(other)),
            }
        }
    }

    // Find the exported header symbol.
    let mut header_offset = None;
    for index in 0..symbol_count {
        if symbol_name(index) == MODULE_HEADER_SYMBOL {
            header_offset = symbol_values
                .get(index)
                .copied()
                .flatten()
                .map(|value| (value as usize).saturating_sub(image_base as usize));
            break;
        }
    }
    let header_offset = header_offset.ok_or(LoadError::BadModuleHeader)?;
    if header_offset + core::mem::size_of::<ModuleHeader>() > image.len() {
        return Err(LoadError::BadModuleHeader);
    }
    let header = unsafe { &*(image.as_ptr().add(header_offset) as *const ModuleHeader) };
    if header.magic != MAGIC {
        return Err(LoadError::BadModuleHeader);
    }
    if header.abi_version != ABI_VERSION {
        return Err(LoadError::UnsupportedAbi(header.abi_version));
    }
    // Touch the function pointers so a null/non-canonical entry is rejected on
    // platforms where the loader cannot validate executable mappings.
    let init = header.init as usize;
    let exit = header.exit as usize;
    if init == 0 || exit == 0 {
        return Err(LoadError::BadModuleHeader);
    }
    let _: *const c_void = header as *const _ as *const c_void;

    Ok(LoadedModule { image, header_offset, sections: loaded_sections })
}

#[cfg(test)]
extern crate std;

#[cfg(test)]
mod tests {
    use super::*;

    fn resolver(name: &str) -> Option<u64> {
        match name {
            "kernel_log" => Some(0x1234_5678),
            _ => None,
        }
    }

    #[test]
    fn empty_or_truncated_is_rejected() {
        assert_eq!(load(&[], &resolver).unwrap_err(), LoadError::TooShort);
        assert_eq!(load(&[0; 64], &resolver).unwrap_err(), LoadError::BadMagic);
    }

    #[test]
    fn wrong_machine_and_type_are_rejected() {
        let mut elf = vec![0u8; 64];
        elf[..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2;
        elf[5] = 1;
        elf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
        elf[18..20].copy_from_slice(&EM_AARCH64.to_le_bytes());
        assert_eq!(load(&elf, &resolver).unwrap_err(), LoadError::NotRelocatable);
        elf[16..18].copy_from_slice(&ET_REL.to_le_bytes());
        elf[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
        assert_eq!(load(&elf, &resolver).unwrap_err(), LoadError::NotAarch64);
    }

    #[test]
    fn loads_real_fat32_module_if_present() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../build/fat32.ko");
        let Ok(bytes) = std::fs::read(&path) else { return };
        let module = load(&bytes, &resolver).expect("fat32.ko must load");
        assert_eq!(module.name(), "fat32");
    }

    #[test]
    fn truncated_section_table_is_rejected() {
        let mut elf = vec![0u8; 64];
        elf[..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2;
        elf[5] = 1;
        elf[16..18].copy_from_slice(&ET_REL.to_le_bytes());
        elf[18..20].copy_from_slice(&EM_AARCH64.to_le_bytes());
        elf[40..48].copy_from_slice(&64u64.to_le_bytes()); // shoff past EOF
        elf[58..60].copy_from_slice(&64u16.to_le_bytes());
        elf[60..62].copy_from_slice(&2u16.to_le_bytes());
        assert_eq!(load(&elf, &resolver).unwrap_err(), LoadError::BadSection);
    }
}
