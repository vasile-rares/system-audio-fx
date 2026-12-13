// A build script may panic: it runs on the developer's machine, not in audiodg.exe.
#![allow(clippy::expect_used)]

fn main() {
    println!("cargo:rerun-if-changed=sfx_apo.rc");
    // Only the DLL gets the version resource, not the test binaries.
    embed_resource::compile_for_cdylib("sfx_apo.rc", embed_resource::NONE)
        .manifest_required()
        .expect("could not compile sfx_apo.rc (is the Windows SDK's rc.exe installed?)");
}
