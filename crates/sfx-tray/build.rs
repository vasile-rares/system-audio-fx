// A build script may panic: it runs on the developer's machine.
#![allow(clippy::expect_used)]

fn main() {
    println!("cargo:rerun-if-changed=tray.rc");
    println!("cargo:rerun-if-changed=assets/tray.ico");
    // Only the program gets the icon, not the library or the test binaries.
    embed_resource::compile_for("tray.rc", ["sfx-tray"], embed_resource::NONE)
        .manifest_required()
        .expect("could not compile tray.rc (is the Windows SDK's rc.exe installed?)");
}
