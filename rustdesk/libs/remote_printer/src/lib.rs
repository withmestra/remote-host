//! Mestra Remote ships no printer driver. These functions exist so that RustDesk's installer code, which still names them, compiles.
use std::io;

pub fn is_rd_printer_installed(_app_name: &str) -> Result<bool, io::Error> {
    Ok(false)
}

pub fn install_update_printer(_app_name: &str) -> Result<(), io::Error> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "printer driver is not part of Mestra Remote",
    ))
}

pub fn uninstall_printer(_app_name: &str) {}
