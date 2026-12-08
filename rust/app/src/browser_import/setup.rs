#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::{env, fs, io::Write as _};

use crate::error::{Error, Result};

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn setup() -> Result<()> {
    use serde_json::json;

    use super::{CHROME_ORIGIN, FIREFOX_ID, HOST_MANIFEST, local_error};
    use crate::local::{cache_directory, write_owner_only};

    let cache = cache_directory()
        .ok_or_else(|| Error::api("Could not locate the home directory for browser setup."))?;
    let home = cache
        .parent()
        .ok_or_else(|| Error::api("Could not locate the home directory."))?;
    let executable = env::current_exe().map_err(local_error)?;
    let executable = executable
        .to_str()
        .ok_or_else(|| Error::input("The tweetctl executable path must be valid UTF-8."))?;
    let extension = cache.join("browser-extension");
    for (name, source) in [
        (
            "manifest.json",
            include_bytes!("../../../../browser-extension/manifest.json").as_slice(),
        ),
        (
            "background.js",
            include_bytes!("../../../../browser-extension/background.js").as_slice(),
        ),
    ] {
        write_owner_only(&extension.join(name), source).map_err(local_error)?;
    }

    #[cfg(target_os = "macos")]
    let (chrome, firefox) = (
        home.join("Library/Application Support/Google/Chrome/NativeMessagingHosts"),
        home.join("Library/Application Support/Mozilla/NativeMessagingHosts"),
    );
    #[cfg(target_os = "linux")]
    let (chrome, firefox) = (
        home.join(".config/google-chrome/NativeMessagingHosts"),
        home.join(".mozilla/native-messaging-hosts"),
    );

    for (directory, field, allowed) in [
        (chrome, "allowed_origins", format!("{CHROME_ORIGIN}/")),
        (firefox, "allowed_extensions", FIREFOX_ID.into()),
    ] {
        let manifest = json!({
            "name": "com.tweetctl.browser_import",
            "description": "Send the selected X tab's loaded posts to tweetctl",
            "path": executable,
            "type": "stdio",
            field: [allowed],
        });
        fs::create_dir_all(&directory).map_err(local_error)?;
        let mut file = tempfile::NamedTempFile::new_in(&directory).map_err(local_error)?;
        serde_json::to_writer_pretty(&mut file, &manifest).map_err(|error| {
            Error::api(format!(
                "Could not write the browser host manifest: {error}"
            ))
        })?;
        file.persist(directory.join(HOST_MANIFEST))
            .map_err(|error| local_error(error.error))?;
    }

    let mut output = std::io::stdout().lock();
    writeln!(output, "Chrome: Load unpacked from {}", extension.display()).map_err(local_error)?;
    writeln!(
        output,
        "Firefox: Load Temporary Add-on from {}",
        extension.join("manifest.json").display()
    )
    .map_err(local_error)?;
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn setup() -> Result<()> {
    Err(Error::usage(
        "Browser setup currently supports macOS and Linux.",
    ))
}
