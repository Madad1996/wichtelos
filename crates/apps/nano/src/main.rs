//! Loadable `nano.elf` app image (fixed load address 0x5050_0000).
#![no_std]
#![no_main]

rkos_app_rt::export_app!(rkos_app_nano::NanoApp, rkos_app_nano::NanoApp::new());
