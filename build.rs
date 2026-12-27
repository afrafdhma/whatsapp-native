fn main() {
    #[cfg(target_os = "windows")]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "WhatsApp Native");
        res.set("FileDescription", "WhatsApp Web Native Desktop (Optimized Rust + WebView2)");
        res.set("LegalCopyright", "Local desktop wrapper for WhatsApp Web");
        res.compile().expect("Failed to compile Windows resources");
    }
}
