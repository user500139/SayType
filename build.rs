use std::{env, path::PathBuf};

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let info =
            PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("native/Info.plist");
        println!("cargo:rerun-if-changed=native/Info.plist");
        println!("cargo:rerun-if-changed=native/macos");
        cc::Build::new()
            .files([
                "native/macos/text_input.m",
                "native/macos/chrome_editor.m",
                "native/macos/runtime.m",
                "native/macos/overlay.m",
            ])
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .compile("saytype_macos");
        for framework in [
            "AppKit",
            "ApplicationServices",
            "AVFoundation",
            "Foundation",
        ] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
        println!(
            "cargo:rustc-link-arg=-Wl,-sectcreate,__TEXT,__info_plist,{}",
            info.display()
        );
    }
}
