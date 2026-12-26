fn main() {
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/sub-studio-logo.ico");
        res.set("ProductName", "Sub Studio Launcher");
        res.set("FileDescription", "Sub Studio Game Launcher");
        if let Err(e) = res.compile() {
            println!("cargo:warning=Failed to embed Windows icon: {e}");
        }
    }
}
