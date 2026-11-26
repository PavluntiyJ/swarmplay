//! Embeds the Windows application manifest into `swarmplay.exe`.
//!
//! The default manifest from `embed-manifest` declares a dependency on Common Controls v6,
//! which `rfd`'s `common-controls-v6` feature needs for task dialogs with custom button labels
//! ("Yes, open links in Swarmplay" / "Not now"), plus per-monitor DPI awareness and long-path
//! support. Only binary targets are affected (`cargo:rustc-link-arg-bins`).

fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_manifest::embed_manifest(embed_manifest::new_manifest("Swarmplay.Launcher"))
            .expect("unable to embed the Windows application manifest");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
