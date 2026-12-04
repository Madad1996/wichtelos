//! Testable filesystem operations for the Dateien app.
#![cfg_attr(not(test), no_std)]
extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use rkos_app::Vfs;

pub trait Fs {
    fn exists(&self, path: &str) -> bool;
    fn is_dir(&self, path: &str) -> bool;
    fn read(&self, path: &str) -> Option<Vec<u8>>;
    fn write(&self, path: &str, bytes: &[u8]) -> Result<(), ()>;
    fn mkdir(&self, path: &str) -> Result<(), ()>;
    fn remove(&self, path: &str) -> Result<(), ()>;
    fn list(&self, path: &str) -> Vec<String>;
}

pub struct RealFs;

impl Fs for RealFs {
    #[cfg(all(target_arch = "aarch64", target_os = "none"))]
    fn exists(&self, path: &str) -> bool { rkos_app::ProcessVfs.exists(path) }
    #[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
    fn exists(&self, _path: &str) -> bool { false }
    #[cfg(all(target_arch = "aarch64", target_os = "none"))]
    fn is_dir(&self, path: &str) -> bool { rkos_app::ProcessVfs.is_dir(path) }
    #[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
    fn is_dir(&self, _path: &str) -> bool { false }
    #[cfg(all(target_arch = "aarch64", target_os = "none"))]
    fn read(&self, path: &str) -> Option<Vec<u8>> { rkos_app::vfs::read_file(path) }
    #[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
    fn read(&self, _path: &str) -> Option<Vec<u8>> { None }
    #[cfg(all(target_arch = "aarch64", target_os = "none"))]
    fn write(&self, path: &str, bytes: &[u8]) -> Result<(), ()> { rkos_app::vfs::write_file(path, bytes).map_err(|_| ()) }
    #[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
    fn write(&self, _path: &str, _bytes: &[u8]) -> Result<(), ()> { Err(()) }
    #[cfg(all(target_arch = "aarch64", target_os = "none"))]
    fn mkdir(&self, path: &str) -> Result<(), ()> { rkos_app::ProcessVfs.mkdir(path).map_err(|_| ()) }
    #[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
    fn mkdir(&self, _path: &str) -> Result<(), ()> { Err(()) }
    #[cfg(all(target_arch = "aarch64", target_os = "none"))]
    fn remove(&self, path: &str) -> Result<(), ()> { rkos_app::ProcessVfs.remove(path).map_err(|_| ()) }
    #[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
    fn remove(&self, _path: &str) -> Result<(), ()> { Err(()) }
    #[cfg(all(target_arch = "aarch64", target_os = "none"))]
    fn list(&self, path: &str) -> Vec<String> {
        rkos_app::ProcessVfs.list(path).into_iter().map(|entry| entry.name).collect()
    }
    #[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
    fn list(&self, _path: &str) -> Vec<String> { Vec::new() }
}

pub fn copy_tree<F: Fs>(fs: &F, source: &str, target: &str, depth: usize) -> Result<(), &'static str> {
    if depth > 32 { return Err("Rekursionstiefe erreicht"); }
    if fs.is_dir(source) {
        fs.mkdir(target).map_err(|_| "Zielordner anlegen fehlgeschlagen")?;
        for name in fs.list(source) {
            copy_tree(fs, &alloc::format!("{source}/{name}"), &alloc::format!("{target}/{name}"), depth + 1)?;
        }
        Ok(())
    } else {
        let bytes = fs.read(source).ok_or("Quelle nicht lesbar")?;
        fs.write(target, &bytes).map_err(|_| "Schreiben fehlgeschlagen")
    }
}

pub fn remove_tree<F: Fs>(fs: &F, path: &str, depth: usize) -> Result<(), &'static str> {
    if depth > 32 { return Err("Rekursionstiefe erreicht"); }
    if fs.is_dir(path) && !fs.list(path).is_empty() { return Err("Verzeichnis nicht leer"); }
    fs.remove(path).map_err(|_| "Loeschen fehlgeschlagen")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct Mock { nodes: RefCell<BTreeMap<String, Option<Vec<u8>>>> }
    impl Mock {
        fn dir(&self, p: &str) { self.nodes.borrow_mut().insert(p.into(), None); }
        fn file(&self, p: &str, b: &[u8]) { self.nodes.borrow_mut().insert(p.into(), Some(b.to_vec())); }
    }
    impl Fs for Mock {
        fn exists(&self, p: &str) -> bool { self.nodes.borrow().contains_key(p) }
        fn is_dir(&self, p: &str) -> bool { matches!(self.nodes.borrow().get(p), Some(None)) }
        fn read(&self, p: &str) -> Option<Vec<u8>> { self.nodes.borrow().get(p).cloned().flatten() }
        fn write(&self, p: &str, b: &[u8]) -> Result<(), ()> { self.nodes.borrow_mut().insert(p.into(), Some(b.to_vec())); Ok(()) }
        fn mkdir(&self, _p: &str) -> Result<(), ()> { Ok(()) }
        fn remove(&self, p: &str) -> Result<(), ()> { self.nodes.borrow_mut().remove(p); Ok(()) }
        fn list(&self, p: &str) -> Vec<String> {
            let prefix = format!("{}/", p.trim_end_matches('/'));
            self.nodes.borrow().keys().filter(|k| k.starts_with(&prefix) && !k[prefix.len()..].contains('/'))
                .map(|k| k[prefix.len()..].to_string()).collect()
        }
    }
    struct Copy<'a>(&'a Mock, &'a Mock);
    impl Fs for Copy<'_> {
        fn exists(&self, p: &str) -> bool { self.0.exists(p) }
        fn is_dir(&self, p: &str) -> bool { self.0.is_dir(p) }
        fn read(&self, p: &str) -> Option<Vec<u8>> { self.0.read(p) }
        fn write(&self, p: &str, b: &[u8]) -> Result<(), ()> { self.1.write(p, b) }
        fn mkdir(&self, p: &str) -> Result<(), ()> { self.1.mkdir(p) }
        fn remove(&self, _p: &str) -> Result<(), ()> { Ok(()) }
        fn list(&self, p: &str) -> Vec<String> { self.0.list(p) }
    }

    #[test]
    fn copies_file_and_tree() {
        let fs = Mock::default();
        fs.dir("/src"); fs.file("/src/a.txt", b"hi"); fs.dir("/src/sub"); fs.file("/src/sub/b", b"x");
        let target = Mock::default();
        let facade = Copy(&fs, &target);
        copy_tree(&facade, "/src", "/dst", 0).unwrap();
        assert_eq!(target.read("/dst/a.txt").unwrap(), b"hi");
        assert_eq!(target.read("/dst/sub/b").unwrap(), b"x");
    }

    #[test]
    fn recursion_limit_is_an_error() {
        let fs = Mock::default(); fs.dir("/a");
        let target = Mock::default();
        let facade = Copy(&fs, &target);
        assert_eq!(copy_tree(&facade, "/a", "/b", 33), Err("Rekursionstiefe erreicht"));
    }
}
