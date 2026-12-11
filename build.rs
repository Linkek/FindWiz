fn main() {
    println!("cargo:rerun-if-changed=assets/findwiz.ico");
    #[cfg(feature = "desktop")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("assets/findwiz.ico")
            .set("ProductName", "FindWiz")
            .set("FileDescription", "FindWiz file finder")
            .compile_for("findwiz")
            .expect("compile the FindWiz Windows icon resource");
    }
}

