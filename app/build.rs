fn main() -> std::io::Result<()> {
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows") {
        println!("cargo:rerun-if-changed=assets/images/xinghe-logo-blue.ico");
        winresource::WindowsResource::new()
            .set_icon("assets/images/xinghe-logo-blue.ico")
            .compile()?;
    }
    Ok(())
}
