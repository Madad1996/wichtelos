//! Loadable `sysinfo.elf` app image (fixed load address 0x5010_0000).
#![no_std]
#![no_main]

rkos_app_rt::export_app!(
    rkos_app_sysinfo::SysInfoApp,
    rkos_app_sysinfo::SysInfoApp::new()
);
