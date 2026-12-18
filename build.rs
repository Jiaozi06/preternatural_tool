fn main() -> std::io::Result<()> {
    const ICON: &str = "assets/toolbox.ico";
    const MANIFEST: &str = "assets/app.manifest";
    println!("cargo:rerun-if-changed={ICON}");
    println!("cargo:rerun-if-changed={MANIFEST}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut resource = winresource::WindowsResource::new();
        let edition = if std::env::var_os("CARGO_FEATURE_INPUT_TEST").is_some() {
            " 切枪增强-空格开火测试版"
        } else {
            ""
        };
        let name = format!("绿玩变异工具箱 v{}{edition}", env!("CARGO_PKG_VERSION"));
        let title = format!("{name} ©Jiaozi");
        resource
            .set_icon(ICON)
            .set_manifest_file(MANIFEST)
            .set("ProductName", &title)
            .set("FileDescription", &title)
            .set("OriginalFilename", &format!("{name}.exe"))
            .set("LegalCopyright", "©Jiaozi");
        resource.compile()?;
    }
    Ok(())
}
