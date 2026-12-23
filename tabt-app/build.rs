// The product identity is baked in at compile time (see src/branding.rs), so the crate has to be
// rebuilt when the Makefile switches between the development and the release identity.
fn main() {
    println!("cargo:rerun-if-changed=src/documents.m");
    println!("cargo:rerun-if-changed=src/workspaces.m");
    println!("cargo:rerun-if-changed=src/transfer.m");
    println!("cargo:rerun-if-changed=src/launcher.m");
    println!("cargo:rerun-if-changed=src/workbench.m");
    println!("cargo:rerun-if-changed=src/history.m");
    println!("cargo:rustc-link-lib=framework=Security");
    cc::Build::new()
        .file("src/workbench.m")
        .file("src/history.m")
        .file("src/documents.m")
        .file("src/workspaces.m")
        .file("src/transfer.m")
        .file("src/launcher.m")
        .flag("-fobjc-arc")
        .compile("documents");
    println!("cargo:rustc-link-lib=framework=WebKit");
    println!("cargo:rustc-link-lib=framework=UniformTypeIdentifiers");
    println!("cargo:rerun-if-env-changed=TABT_APP_NAME");
    println!("cargo:rerun-if-env-changed=TABT_CONFIG_DIR");
}
