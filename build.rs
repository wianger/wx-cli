fn main() {
    println!("cargo:rerun-if-changed=vendor/silk");
    let sources = std::fs::read_dir("vendor/silk")
        .expect("vendor/silk")
        .map(|entry| entry.expect("vendor/silk").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "c"));
    cc::Build::new()
        .files(sources)
        .include("vendor/silk")
        .warnings(false)
        .flag_if_supported("-w")
        .compile("silk");
}
