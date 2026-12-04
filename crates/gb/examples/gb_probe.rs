//! Temporary host probe: load a ROM and clock frames, printing every step.
use std::env;

fn main() {
    let path = env::args().nth(1).expect("usage: gb_probe <rom>");
    let rom = std::fs::read(&path).expect("read rom");
    println!("rom {path} len={} ({} KiB)", rom.len(), rom.len() / 1024);
    if rom.len() >= 0x150 {
        println!(
            "header: type=0x{:02x} rom_size=0x{:02x} ram_size=0x{:02x} cgb=0x{:02x}",
            rom[0x147], rom[0x148], rom[0x149], rom[0x143]
        );
    }
    match rkos_gb::GameBoy::new(rom) {
        Ok(mut gb) => {
            println!("ok title={:?} mapper={}", gb.title(), gb.mapper());
            for i in 0..600 {
                let _ = gb.run_frame();
                if i % 60 == 0 {
                    println!("frame {i} ok serial={:?}", gb.serial_output());
                }
            }
            println!("600 frames ok");
        }
        Err(e) => println!("ERROR: {}", e.as_str()),
    }
}
