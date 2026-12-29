//! Tells the linker where the ncnn library is: `third_party/ncnn/lib` in
//! the project folder (not in git; `docs/plugins.md` says how to get it).

fn main() {
    let lib = concat!(env!("CARGO_MANIFEST_DIR"), "/../../third_party/ncnn/lib");
    println!("cargo:rustc-link-search=native={lib}");
    println!("cargo:rerun-if-changed=build.rs");
}
