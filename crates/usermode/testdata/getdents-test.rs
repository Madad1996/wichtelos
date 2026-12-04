//! Userland check for `getdents64` on the RKPK `/apps` directory.

fn main() {
    let mut names = Vec::new();
    match std::fs::read_dir("/apps") {
        Ok(entries) => {
            for entry in entries.flatten() {
                names.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
        Err(error) => {
            println!("getdents-test: FAIL open /apps: {error}");
            std::process::exit(1);
        }
    }
    names.sort();
    println!("getdents-test: entries={names:?}");
    if names.iter().any(|name| name == "foo.elf") && names.iter().any(|name| name == "bar.elf") {
        println!("getdents-test: OK");
    } else {
        println!("getdents-test: incomplete");
        std::process::exit(1);
    }
}
