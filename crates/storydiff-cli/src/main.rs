fn main() -> std::process::ExitCode {
    eprintln!(
        "storydiff {}: not implemented yet",
        env!("CARGO_PKG_VERSION")
    );
    std::process::ExitCode::from(storydiff_core::ExitCode::UsageOrConfig as u8)
}
