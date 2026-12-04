fn main() {
    println!("cargo:rerun-if-env-changed=DERIV_APP_ID");
    let release = std::env::var("PROFILE").as_deref() == Ok("release");
    let app_id = std::env::var("DERIV_APP_ID").unwrap_or_default();
    if release && app_id.trim().is_empty() {
        panic!("DERIV_APP_ID must be set for release builds (the Deriv PAT app ID).");
    }
    tauri_build::build()
}
