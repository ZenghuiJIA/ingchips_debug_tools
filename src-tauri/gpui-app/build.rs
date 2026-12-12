fn main() {
    #[cfg(target_os = "windows")]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../icons/icon.ico");
        res.set("ProductName", "AI-HIL Debugger");
        res.set("FileDescription", "AI-HIL Embedded Hardware-in-the-Loop Debugger (GPUI Native)");
        res.set("LegalCopyright", "Apache-2.0");
        if let Err(e) = res.compile() {
            println!("cargo:warning=Failed to embed Windows icon resource: {}", e);
        }
    }
    println!("cargo:rerun-if-changed=../icons/icon.ico");
}
