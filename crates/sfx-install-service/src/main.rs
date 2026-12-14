//! `sfx-install-service`: the command line of the install service (M5, D-63). The service entry
//! (`run`) comes in step 4.

#[cfg(windows)]
mod cli;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use clap::Parser;

    match cli::run(cli::Cli::parse()) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            if access_denied(&error) {
                eprintln!("hint: this needs administrator rights; open an elevated terminal.");
            }
            std::process::ExitCode::FAILURE
        }
    }
}

/// Windows says "Access is denied. (os error 5)" for a registry or file write without rights.
#[cfg(windows)]
fn access_denied(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        let text = cause.to_string();
        text.contains("os error 5") || text.contains("Access is denied")
    })
}

#[cfg(not(windows))]
fn main() {
    eprintln!("sfx-install-service runs on Windows only.");
}
