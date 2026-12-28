#![windows_subsystem = "windows"]

// The EXE owns this message loop. The ASIO DLL uses the embedded session entry point.
fn main() {
    asio_desktop::standalone()
}
