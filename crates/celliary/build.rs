fn main() {
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=celliary.ico");
        winresource::WindowsResource::new()
            .set_icon("celliary.ico")
            .set("ProductName", "Celliary")
            .set("FileDescription", "Celliary")
            .compile()
            .expect("compile the Celliary Windows resources");
    }
}
