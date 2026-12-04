#![no_std]
#![no_main]
extern crate alloc;

use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;

use rkos_app::rkos_theme::Palette;
use rkos_app::{app_main, App, AppKey, PointerEvent, ProcessVfs, Vfs};
use rkos_app::PointerKind;
use rkos_terminal::ramfs::DirEntry;
use rkos_app_files_framework::{copy_tree, remove_tree, RealFs};

#[derive(Clone)]
struct Item {
    name: String,
    is_dir: bool,
    size: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dialog {
    None,
    Delete,
    Rename,
    NewDir,
    Location,
}

fn log(text: &str) {
    unsafe {
        core::arch::asm!("svc #0", in("x8") 64u64, inlateout("x0") 2u64 => _, in("x1") text.as_ptr() as u64, in("x2") text.len() as u64, options(nostack));
    }
}

struct Browser {
    cwd: String,
    items: Vec<Item>,
    selected: usize,
    marked: Vec<String>,
    clipboard: Vec<String>,
    cut: bool,
    status: String,
    dialog: Dialog,
    input: String,
    menu: Option<(i32, i32)>,
    menu_index: usize,
}

impl Browser {
    fn new() -> Self {
        let mut b = Self {
            cwd: String::from("/"),
            items: Vec::new(),
            selected: 0,
            marked: Vec::new(),
            clipboard: Vec::new(),
            cut: false,
            status: String::from("Space markieren  c/x/v  Entf  F2  n  r"),
            dialog: Dialog::None,
            input: String::new(),
            menu: None,
            menu_index: 0,
        };
        b.refresh();
        if ProcessVfs.exists("/disk/files-selftest") {
            b.selftest();
        }
        b
    }

    fn find_name(&self, cwd: &str, wanted: &str) -> Option<String> {
        ProcessVfs
            .list(cwd)
            .into_iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(wanted))
            .map(|entry| entry.name)
    }

    fn selftest(&mut self) {
        log("files: selftest start\n");
        let a = self.find_name("/disk", "A.TXT").unwrap_or_else(|| String::from("A.TXT"));
        let b = self.find_name("/disk", "B.TXT").unwrap_or_else(|| String::from("B.TXT"));
        let dir = self.find_name("/disk", "DIR").unwrap_or_else(|| String::from("DIR"));
        let _ = ProcessVfs.mkdir("/disk/TARGET");
        let _ = ProcessVfs.mkdir("/disk/TARGET2");
        let a_src = alloc::format!("/disk/{a}");
        let b_src = alloc::format!("/disk/{b}");
        let dir_src = alloc::format!("/disk/{dir}");
        let a_dst = alloc::format!("/disk/TARGET/{a}");
        match copy_tree(&RealFs, &a_src, &a_dst, 0) {
            Ok(()) if ProcessVfs.exists(&a_dst) => log("files: copy ok\n"),
            Ok(()) => log("files: copy failed (missing target)\n"),
            Err(e) => log(&alloc::format!("files: copy failed {e}\n")),
        }
        let dir_dst = alloc::format!("/disk/TARGET2/{dir}");
        match copy_tree(&RealFs, &dir_src, &dir_dst, 0) {
            Ok(()) if ProcessVfs.exists(&alloc::format!("{dir_dst}/")) || ProcessVfs.is_dir(&dir_dst) => {
                log("files: copy-dir ok\n")
            }
            Ok(()) => log("files: copy-dir failed\n"),
            Err(e) => log(&alloc::format!("files: copy-dir failed {e}\n")),
        }
        let b_dst = alloc::format!("/disk/TARGET/{b}");
        match copy_tree(&RealFs, &b_src, &b_dst, 0) {
            Ok(()) if ProcessVfs.exists(&b_dst) && !ProcessVfs.exists(&b_src) => log("files: cut ok\n"),
            Ok(()) => {
                match remove_tree(&RealFs, &b_src, 0) {
                    Ok(()) if !ProcessVfs.exists(&b_src) => log("files: cut ok\n"),
                    Ok(()) => log("files: cut failed (source remains after remove)\n"),
                    Err(e) => log(&alloc::format!("files: cut failed: {e}\n")),
                }
            }
            Err(e) => log(&alloc::format!("files: cut failed: {e}\n")),
        }
        match remove_tree(&RealFs, &a_src, 0) {
            Ok(()) if !ProcessVfs.exists(&a_src) => log("files: delete ok\n"),
            Ok(()) => log("files: delete failed (source remains)\n"),
            Err(e) => log(&alloc::format!("files: delete failed: {e}\n")),
        }
        log("files: selftest done\n");
        self.cwd = String::from("/disk/DIR");
        self.selected = 0;
        self.refresh();
    }

    fn refresh(&mut self) {
        if !ProcessVfs.is_dir(&self.cwd) {
            self.cwd = String::from("/");
        }
        self.items.clear();
        self.items = ProcessVfs
            .list(&self.cwd)
            .into_iter()
            .map(|e: DirEntry| Item { name: e.name, is_dir: e.is_dir, size: e.size })
            .collect();
        self.items.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        self.selected = self.selected.min(self.items.len().saturating_sub(1));
    }

    fn path(&self, name: &str) -> String {
        if self.cwd == "/" { alloc::format!("/{name}") } else { alloc::format!("{}/{}", self.cwd, name) }
    }

    fn parent(&self) -> String {
        if self.cwd == "/" { return String::from("/"); }
        match self.cwd.rsplit_once('/') {
            Some((parent, _)) if !parent.is_empty() => String::from(parent),
            _ => String::from("/"),
        }
    }

    fn selected_name(&self) -> Option<String> {
        self.items.get(self.selected).map(|item| item.name.clone())
    }

    fn toggle_mark(&mut self) {
        if let Some(name) = self.selected_name() {
            if let Some(index) = self.marked.iter().position(|marked| marked.eq_ignore_ascii_case(&name)) {
                self.marked.remove(index);
            } else {
                self.marked.push(name);
            }
        }
    }

    fn selection(&self) -> Vec<String> {
        if self.marked.is_empty() {
            self.selected_name().into_iter().collect()
        } else {
            self.marked.clone()
        }
    }

    fn enter(&mut self) {
        if let Some(item) = self.items.get(self.selected).cloned() {
            let path = self.path(&item.name);
            if item.is_dir {
                self.cwd = path;
                self.selected = 0;
                self.marked.clear();
                self.refresh();
            } else {
                self.status = alloc::format!("{} ({} B)", item.name, item.size);
            }
        }
    }

    fn back(&mut self) {
        self.cwd = self.parent();
        self.selected = 0;
        self.marked.clear();
        self.refresh();
    }

    fn copy_files(&mut self) {
        self.clipboard = self.selection().into_iter().map(|name| self.path(&name)).collect();
        self.cut = false;
        log(&alloc::format!("files: copy {:?}\n", self.clipboard));
        self.status = alloc::format!("{} kopiert", self.clipboard.len());
    }

    fn cut_files(&mut self) {
        self.clipboard = self.selection().into_iter().map(|name| self.path(&name)).collect();
        self.cut = true;
        self.status = alloc::format!("{} ausgeschnitten", self.clipboard.len());
    }

    fn paste(&mut self) {
        if self.clipboard.is_empty() { self.status = String::from("Zwischenablage ist leer"); return; }
        if self.cwd.starts_with("/apps") || self.cwd.starts_with("/system") {
            self.status = String::from("Fehler: Ziel ist schreibgeschuetzt");
            return;
        }
        let mut ok = 0usize;
        let mut errors: Vec<String> = Vec::new();
        for source in self.clipboard.clone() {
            let name = source.rsplit('/').next().unwrap_or("datei");
            let target = self.path(name);
            if target.eq_ignore_ascii_case(&source) { errors.push(String::from("Quelle = Ziel")); continue; }
            if ProcessVfs.exists(&target) { errors.push(alloc::format!("{name}: existiert bereits")); continue; }
            match copy_tree(&RealFs, &source, &target, 0) {
                Ok(()) => {
                    ok += 1;
                    if self.cut && remove_tree(&RealFs, &source, 0).is_err() {
                        errors.push(alloc::format!("{name}: Quelle nicht geloescht"));
                    }
                }
                Err(error) => errors.push(alloc::format!("{name}: {error}")),
            }
        }
        log(&alloc::format!("files: paste ok={ok} errors={errors:?}\n"));
        if self.cut { self.clipboard.clear(); self.cut = false; }
        self.status = if errors.is_empty() { alloc::format!("{ok} eingefuegt") } else { alloc::format!("{ok} eingefuegt, Fehler: {}", errors.join("; ")) };
        self.refresh();
    }

    fn start_delete(&mut self) {
        if self.selection().is_empty() { return; }
        self.dialog = Dialog::Delete;
        self.input.clear();
    }

    fn delete_selection(&mut self) {
        let mut ok = 0usize;
        let mut errors = Vec::new();
        for name in self.selection() {
            let path = self.path(&name);
            if path.starts_with("/apps") || path.starts_with("/system") {
                errors.push(alloc::format!("{name}: schreibgeschuetzt"));
                continue;
            }
            match remove_tree(&RealFs, &path, 0) {
                Ok(()) => ok += 1,
                Err(error) => errors.push(alloc::format!("{name}: {error}")),
            }
        }
        self.marked.clear();
        self.status = if errors.is_empty() { alloc::format!("{ok} geloescht") } else { alloc::format!("{ok} geloescht, Fehler: {}", errors.join("; ")) };
        self.refresh();
    }

    fn rename_current(&mut self) {
        if let Some(name) = self.selected_name() {
            self.input = name;
            self.dialog = Dialog::Rename;
        }
    }

    fn submit_rename(&mut self) {
        let old = self.selected_name().unwrap_or_default();
        let new = core::mem::take(&mut self.input);
        if old.is_empty() || new.is_empty() || new.contains('/') { self.dialog = Dialog::None; return; }
        let from = self.path(&old);
        let to = self.path(&new);
        self.status = match ProcessVfs.rename(&from, &to) {
            Ok(()) => alloc::format!("{old} -> {new}"),
            Err(_) => String::from("Fehler: Umbenennen fehlgeschlagen"),
        };
        self.dialog = Dialog::None;
        self.refresh();
    }

    fn new_dir(&mut self) {
        self.input.clear();
        self.dialog = Dialog::NewDir;
    }

    fn submit_new_dir(&mut self) {
        let name = core::mem::take(&mut self.input);
        self.dialog = Dialog::None;
        if name.is_empty() { return; }
        let path = self.path(&name);
        if path.starts_with("/apps") || path.starts_with("/system") {
            self.status = String::from("Fehler: Ziel ist schreibgeschuetzt");
            return;
        }
        self.status = match ProcessVfs.mkdir(&path) {
            Ok(()) => alloc::format!("Ordner {name} angelegt"),
            Err(_) => String::from("Fehler: Ordner anlegen fehlgeschlagen"),
        };
        self.refresh();
    }

    const MENU: [&'static str; 8] = [
        "Oeffnen", "Kopieren", "Ausschneiden", "Einfuegen",
        "Umbenennen", "Neuer Ordner", "Loeschen", "Aktualisieren",
    ];

    fn row_at(&self, y: i32) -> Option<usize> {
        if y < 28 { return None; }
        let row = ((y - 30) / 17) as usize;
        (row < self.items.len()).then_some(row)
    }

    fn menu_action(&mut self, index: usize) {
        self.menu = None;
        match index {
            0 => self.enter(),
            1 => self.copy_files(),
            2 => self.cut_files(),
            3 => self.paste(),
            4 => self.rename_current(),
            5 => self.new_dir(),
            6 => self.start_delete(),
            7 => { self.status = String::from("aktualisiert"); self.refresh(); }
            _ => {}
        }
    }

    fn pointer(&mut self, event: PointerEvent) {
        let right = event.buttons & 2 != 0;
        let left = event.buttons & 1 != 0;
        if event.kind == PointerKind::Move {
            if let Some((mx, my)) = self.menu {
                let index = ((event.y - my - 4) / 18) as i32;
                if event.x >= mx && event.x < mx + 190 && index >= 0 && index < 8 {
                    self.menu_index = index as usize;
                }
            }
            return;
        }
        if event.kind == PointerKind::Button {
            if right {
                if let Some(row) = self.row_at(event.y) {
                    self.selected = row;
                }
                self.menu = Some((event.x.min(440), event.y.min(330)));
                self.menu_index = 0;
                return;
            }
            if left {
                if let Some((mx, my)) = self.menu {
                    let index = ((event.y - my - 4) / 18) as i32;
                    if event.x >= mx && event.x < mx + 190 && index >= 0 && index < 8 {
                        self.menu_action(index as usize);
                    } else {
                        self.menu = None;
                    }
                    return;
                }
                if let Some(row) = self.row_at(event.y) {
                    self.selected = row;
                }
            }
        }
    }

    fn key(&mut self, key: AppKey, mods: u8) {
        let name = self.selected_name().unwrap_or_default();
        log(&alloc::format!("files: key cwd={} sel={} name={}\n", self.cwd, self.selected, name));
        if self.dialog != Dialog::None {
            match key {
                AppKey::Escape => self.dialog = Dialog::None,
                AppKey::Backspace => { self.input.pop(); }
                AppKey::Enter => match self.dialog {
                    Dialog::Rename => self.submit_rename(),
                    Dialog::NewDir => self.submit_new_dir(),
                    Dialog::Location => {
                        let path = core::mem::take(&mut self.input);
                        self.dialog = Dialog::None;
                        if ProcessVfs.is_dir(&path) { self.cwd = path; self.selected = 0; self.refresh(); }
                        else { self.status = String::from("Fehler: Pfad nicht gefunden"); }
                    }
                    Dialog::Delete => {
                        let yes = self.input.eq_ignore_ascii_case("j") || self.input.eq_ignore_ascii_case("y");
                        if yes { self.delete_selection(); }
                        self.dialog = Dialog::None;
                    }
                    Dialog::None => {}
                },
                AppKey::Char(ch) if !ch.is_control() => self.input.push(ch),
                _ => {}
            }
            return;
        }
        if self.menu.is_some() {
            match key {
                AppKey::Escape => self.menu = None,
                AppKey::Up => self.menu_index = self.menu_index.saturating_sub(1),
                AppKey::Down => self.menu_index = (self.menu_index + 1).min(7),
                AppKey::Enter => { let index = self.menu_index; self.menu_action(index); }
                _ => {}
            }
            return;
        }
        let shift = mods & 1 != 0;
        match key {
            AppKey::Up => self.selected = self.selected.saturating_sub(1),
            AppKey::Down => self.selected = (self.selected + 1).min(self.items.len().saturating_sub(1)),
            AppKey::Enter => self.enter(),
            AppKey::Backspace => self.back(),
            AppKey::Char(' ') => self.toggle_mark(),
            AppKey::Char('a') | AppKey::Char('A') if mods & 4 != 0 => self.marked = self.items.iter().map(|i| i.name.clone()).collect(),
            AppKey::Char('c') | AppKey::Char('C') => self.copy_files(),
            AppKey::Char('x') | AppKey::Char('X') => self.cut_files(),
            AppKey::Char('v') | AppKey::Char('V') => self.paste(),
            AppKey::Char('n') | AppKey::Char('N') => self.new_dir(),
            AppKey::Char('/') => { self.input = self.cwd.clone(); self.dialog = Dialog::Location; }
            AppKey::Char('r') | AppKey::Char('R') => { self.status = String::from("aktualisiert"); self.refresh(); }
            AppKey::F(2) => self.rename_current(),
            AppKey::Delete => {
                if shift { self.delete_selection(); } else { self.start_delete(); }
            }
            _ => {}
        }
    }
}

fn main(app: &mut App) {
    app.window("Dateien", 640, 480);
    let browser = Rc::new(RefCell::new(Browser::new()));
    let frame = Rc::clone(&browser);
    app.on_frame(move |surface| {
        let mut b = frame.borrow_mut();
        let Some(mut fb) = surface.framebuffer() else { return; };
        let palette = Palette::dark();
        fb.clear(palette.window);
        fb.draw_text(10, 8, &b.cwd, palette.accent);
        let mut y = 30;
        for (index, item) in b.items.iter().take(20).enumerate() {
            let selected = index == b.selected;
            let marked = b.marked.iter().any(|name| name.eq_ignore_ascii_case(&item.name));
            if selected { fb.fill_rect(6, y - 2, 620, 16, palette.menu); }
            // Simple 2D icons: folder with tab, document with folded corner.
            let icon_x = 10;
            let icon_y = y - 1;
            if item.is_dir {
                fb.fill_rect(icon_x, icon_y + 2, 14, 10, palette.accent);
                fb.fill_rect(icon_x, icon_y, 6, 3, palette.accent);
            } else {
                fb.fill_rect(icon_x + 1, icon_y, 10, 13, palette.text_dim);
                fb.fill_rect(icon_x + 8, icon_y, 3, 3, palette.window);
            }
            let mark = if marked { "* " } else { "  " };
            fb.draw_text(30, y, &alloc::format!("{mark}{}", item.name), if selected { palette.accent } else { palette.text });
            y += 17;
        }
        if b.dialog != Dialog::None {
            fb.fill_rect(80, 180, 480, 80, palette.menu);
            let prompt = match b.dialog {
                Dialog::Delete => alloc::format!("{} Dateien loeschen? [j/N]", b.selection().len()),
                Dialog::Rename => alloc::format!("Umbenennen: {}", b.input),
                Dialog::NewDir => alloc::format!("Neuer Ordner: {}", b.input),
                Dialog::Location => alloc::format!("Pfad: {}", b.input),
                Dialog::None => String::new(),
            };
            fb.draw_text(94, 205, &prompt, palette.text);
        }
        fb.draw_text(10, 450, &b.status, palette.text_dim);
        if let Some((mx, my)) = b.menu {
            fb.fill_rect(mx, my, 190, 8 * 18 + 8, palette.menu);
            for (index, item) in Browser::MENU.iter().enumerate() {
                let y = my + 4 + index as i32 * 18;
                if index == b.menu_index { fb.fill_rect(mx + 2, y - 1, 186, 17, palette.accent); }
                fb.draw_text(mx + 8, y, item, if index == b.menu_index { palette.window } else { palette.text });
            }
        }
    });
    let keys = Rc::clone(&browser);
    app.on_key_mods(move |key, mods| keys.borrow_mut().key(key, mods));
    let pointer = Rc::clone(&browser);
    app.on_pointer(move |event| pointer.borrow_mut().pointer(event));
}

app_main!(main);
