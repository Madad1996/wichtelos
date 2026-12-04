//! Loadable `settings.elf` app image (fixed load address 0x5040_0000).
#![no_std]
#![no_main]

rkos_app_rt::export_app!(
    rkos_app_settings::SettingsApp,
    rkos_app_settings::SettingsApp::new()
);
