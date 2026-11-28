fn main() {
    println!("cargo:rerun-if-env-changed=LEMMATA_RELEASE_EPOCH");
    println!("cargo:rerun-if-env-changed=PROFILE");
    if let Ok(val) = std::env::var("LEMMATA_RELEASE_EPOCH") {
        let trimmed = val.trim();
        if trimmed.parse::<u64>().is_ok_and(|epoch| epoch > 0) {
            println!("cargo:rustc-env=LEMMATA_RELEASE_EPOCH={trimmed}");
            return;
        }
    }
    // In release builds without an explicit LEMMATA_RELEASE_EPOCH, default to the current UTC
    // Unix timestamp so the updater's downgrade check is never silently disabled.
    if std::env::var("PROFILE").as_deref() == Ok("release")
        && let Ok(d) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
    {
        println!("cargo:rustc-env=LEMMATA_RELEASE_EPOCH={}", d.as_secs());
    }
}
