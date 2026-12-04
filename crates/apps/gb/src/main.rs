//! Loadable `gb.elf` app image (fixed load address 0x5030_0000).
#![no_std]
#![no_main]

rkos_app_rt::export_app!(rkos_app_gb::GbApp, rkos_app_gb::GbApp::new());
