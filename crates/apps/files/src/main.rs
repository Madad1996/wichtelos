//! Loadable `files.elf` app image (fixed load address 0x5020_0000).
#![no_std]
#![no_main]

rkos_app_rt::export_app!(rkos_app_files::FilesApp, rkos_app_files::FilesApp::new());
