#[cfg(target_os = "macos")]
fn main() {
    if let Err(err) = yt_rust::macos::runtime::run() {
        eprintln!("yt-rust error: {err}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("yt-rust currently supports macOS only.");
    std::process::exit(1);
}
