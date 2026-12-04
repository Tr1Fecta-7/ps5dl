fn main() {
    println!("cargo:rerun-if-changed=../../ps5dl.elf");
    println!("cargo:rerun-if-changed=../../packaging/windows/ps5dl.rc");
    println!("cargo:rerun-if-changed=../../packaging/windows/ps5dl.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // The exe's icon in Explorer and the taskbar.
        embed_resource::compile("../../packaging/windows/ps5dl.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("couldn't embed the Windows icon");
    }
}
