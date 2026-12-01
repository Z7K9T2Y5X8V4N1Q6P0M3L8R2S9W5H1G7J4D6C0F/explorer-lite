//! Build script responsible for embedding the Windows application manifest.

use embed_manifest::{
    embed_manifest,
    manifest::{ActiveCodePage, DpiAwareness, HeapType, Setting, SupportedOS},
    new_manifest,
};

fn main() {
    // Embed the application manifest only when compiling for Windows targets.
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let manifest = new_manifest(env!("CARGO_PKG_NAME"))
            .supported_os(SupportedOS::Windows10..)
            .active_code_page(ActiveCodePage::System)
            .long_path_aware(Setting::Enabled)
            .dpi_awareness(DpiAwareness::System)
            .heap_type(HeapType::SegmentHeap);

        embed_manifest(manifest).expect("unable to embed manifest file");
    }

    println!("cargo:rerun-if-changed=build.rs");
}
