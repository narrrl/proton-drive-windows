//! Compiles `pdfs-host.rc.in` into the two Windows programs: the icon, the
//! version, and the manifest that asks for current controls and sharp text on
//! every display. `rc.exe` on an MSVC build, mingw's `windres` on a build from
//! Linux.

fn main() {
    for file in ["pdfs-host.rc.in", "pdfs-host.manifest", "icons/app.ico"] {
        println!("cargo:rerun-if-changed={file}");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // Written out with its values: macros on the command line are quoted
    // differently by `rc.exe` and `windres`.
    let version = env!("CARGO_PKG_VERSION");
    let numbers = [
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR"),
        env!("CARGO_PKG_VERSION_PATCH"),
        "0",
    ];
    let script = include_str!("pdfs-host.rc.in")
        .replace("@DIR@", &env!("CARGO_MANIFEST_DIR").replace('\\', "/"))
        .replace("@NUMBERS@", &numbers.join(","))
        .replace("@VERSION@", version);
    let out =
        std::path::Path::new(&std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("pdfs-host.rc");
    std::fs::write(&out, script).expect("write the resource script");
    embed_resource::compile_for(&out, ["pdfs-host", "pdfs-hostw"], embed_resource::NONE)
        .manifest_required()
        .expect("compile the resources");
}
