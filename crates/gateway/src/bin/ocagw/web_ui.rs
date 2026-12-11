use std::{io, process::Command, thread};

pub fn is_graphical() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::env::var_os("DISPLAY").is_some_and(|display| !display.is_empty())
            || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|display| !display.is_empty())
    }
    #[cfg(not(target_os = "linux"))]
    {
        cfg!(any(target_os = "macos", target_os = "windows"))
    }
}

pub fn open(url: &str) -> io::Result<()> {
    if !is_graphical() {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    let opener = "xdg-open";
    #[cfg(target_os = "macos")]
    let opener = "open";
    #[cfg(target_os = "windows")]
    let opener = "explorer.exe";
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    let opener = return Ok(());

    let mut child = Command::new(opener)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    // The launcher can start the browser itself and keep running.
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}
