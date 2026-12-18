//! Embeds a Windows application manifest declaring long path awareness, and gives
//! the main thread the same 8 MiB stack on Windows as on Linux and macOS.
//!
//! Index files live deep under `.brokspace/databases/`; without the manifest
//! Windows enforces the 260 character limit on brok even when long paths
//! are enabled system-wide (`LongPathsEnabled`), and storage writes fail in
//! deep workspaces.

fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        use embed_manifest::manifest::Setting;
        embed_manifest::embed_manifest(
            embed_manifest::new_manifest("Brokspace.Brok").long_path_aware(Setting::Enabled),
        )
        .expect("unable to embed the Windows manifest");
        // The main thread gets 1 MiB on Windows (8 MiB elsewhere). Parsing the command line and the first await of a
        // command run there, and a debug build of brok outgrew it; give it what Linux and macOS give.
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            println!("cargo:rustc-link-arg-bins=/STACK:8388608");
        } else {
            println!("cargo:rustc-link-arg-bins=-Wl,--stack,8388608");
        }
    }
    println!("cargo:rerun-if-changed=build.rs");
}
