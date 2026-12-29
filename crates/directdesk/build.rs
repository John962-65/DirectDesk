use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }
    // The keyring backend links its own libdbus. GTK and AT-SPI must use
    // system libdbus for both allocation and destruction of their messages.
    let script = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("private-dbus.map");
    fs::write(&script, "{ local: dbus_*; _dbus_*; };\n").unwrap();
    println!(
        "cargo:rustc-link-arg-bin=directdesk=-Wl,--version-script={}",
        script.display()
    );
}
