#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::{env, fs, io::Write as _, path::Path};

#[cfg(any(target_os = "macos", target_os = "linux"))]
use serde_json::{Map, Value, json};

use crate::error::{Error, Result};

#[cfg(any(target_os = "macos", target_os = "linux"))]
const EXTENSION_MANIFEST: &[u8] = include_bytes!("../../../../browser-extension/manifest.json");

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn firefox_manifest() -> Result<Vec<u8>> {
    let mut manifest: Map<String, Value> =
        serde_json::from_slice(EXTENSION_MANIFEST).map_err(|error| {
            Error::api(format!(
                "Could not read the bundled browser manifest: {error}"
            ))
        })?;
    manifest.remove("key");
    manifest.remove("minimum_chrome_version");
    manifest.insert("background".into(), json!({"scripts": ["background.js"]}));
    serde_json::to_vec_pretty(&manifest)
        .map_err(|error| Error::api(format!("Could not write the Firefox manifest: {error}")))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn write_extension(directory: &Path, manifest: &[u8]) -> Result<()> {
    use super::local_error;
    use crate::local::write_owner_only;

    const BACKGROUND: &[u8] = include_bytes!("../../../../browser-extension/background.js");
    write_owner_only(&directory.join("background.js"), BACKGROUND).map_err(local_error)?;
    write_owner_only(&directory.join("manifest.json"), manifest).map_err(local_error)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn setup() -> Result<()> {
    use super::{CHROME_ORIGIN, FIREFOX_ID, HOST_MANIFEST, local_error};
    use crate::local::cache_directory;

    let cache = cache_directory()
        .ok_or_else(|| Error::api("Could not locate the home directory for browser setup."))?;
    let home = cache
        .parent()
        .ok_or_else(|| Error::api("Could not locate the home directory."))?;
    let executable = env::current_exe().map_err(local_error)?;
    let executable = executable
        .to_str()
        .ok_or_else(|| Error::input("The tweetctl executable path must be valid UTF-8."))?;
    let chrome_extension = cache.join("browser-extension");
    let firefox_extension = cache.join("browser-extension-firefox");
    let firefox_manifest = firefox_manifest()?;
    write_extension(&chrome_extension, EXTENSION_MANIFEST)?;
    write_extension(&firefox_extension, &firefox_manifest)?;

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
    writeln!(
        output,
        "Chrome: Load unpacked from {}",
        chrome_extension.display()
    )
    .map_err(local_error)?;
    writeln!(
        output,
        "Firefox: Load Temporary Add-on from {}",
        firefox_extension.join("manifest.json").display()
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

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::{EXTENSION_MANIFEST, Value, firefox_manifest, json};
    use crate::browser_import::FIREFOX_ID;

    #[test]
    fn firefox_manifest_preserves_the_native_id_without_chrome_fields() {
        let chrome: Value = serde_json::from_slice(EXTENSION_MANIFEST).unwrap();
        let firefox: Value = serde_json::from_slice(&firefox_manifest().unwrap()).unwrap();

        assert!(chrome["key"].as_str().is_some_and(|key| !key.is_empty()));
        assert_eq!(chrome["background"]["service_worker"], "background.js");
        assert!(firefox.get("key").is_none());
        assert!(firefox.get("minimum_chrome_version").is_none());
        assert_eq!(firefox["background"], json!({"scripts": ["background.js"]}));
        assert_eq!(
            firefox["browser_specific_settings"]["gecko"]["id"],
            FIREFOX_ID
        );
        assert_eq!(firefox["permissions"], chrome["permissions"]);
    }
}
