fn main() {
    println!("cargo:rerun-if-env-changed=DOC_SYNC_UPDATER_PUBKEY");
    tauri_build::build()
}
