use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use serde::Deserialize;
use serde_json::json;

use crate::{
    error::{Error, Result},
    local::{cache_directory, write_owner_only},
};

use super::{Credentials, web_bearer_value};

const SESSION_FILE: &str = "web-session.json";

pub(crate) fn session_path() -> Option<PathBuf> {
    cache_directory().map(|directory| directory.join(SESSION_FILE))
}

pub(crate) fn credential_source() -> Result<Option<&'static str>> {
    Ok(Credentials::configured()?.map(|(_, source)| source))
}

#[derive(Deserialize)]
struct SavedSession {
    cookie: String,
    bearer: String,
}

impl Credentials {
    pub(super) fn configured() -> Result<Option<(Self, &'static str)>> {
        if let Some(credentials) = Self::from_env()? {
            return Ok(Some((credentials, "explicit X web session")));
        }
        match session_path() {
            Some(path) => Ok(Self::load_at(&path)?.map(|credentials| (credentials, SESSION_FILE))),
            None => Ok(None),
        }
    }

    fn load_at(path: &Path) -> Result<Option<Self>> {
        let contents = match fs::read(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(Error::input(format!(
                    "Could not read {SESSION_FILE}: {error}"
                )));
            }
        };
        let invalid = || {
            Error::input(format!(
                "Invalid {SESSION_FILE}. Import your X web session again."
            ))
        };
        let session: SavedSession = serde_json::from_slice(&contents).map_err(|_| invalid())?;
        let credentials =
            Self::from_explicit(&session.cookie, "", "", web_bearer_value(&session.bearer))
                .map_err(|_| invalid())?
                .ok_or_else(invalid)?;
        Ok(Some(credentials))
    }

    pub(crate) fn save_at(&self, path: &Path) -> Result<()> {
        let cookie = self
            .cookie
            .to_str()
            .map_err(|_| Error::input("Invalid X web session cookie."))?;
        let authorization = self
            .authorization
            .to_str()
            .map_err(|_| Error::input("Invalid X web bearer token."))?;
        let bearer = authorization
            .strip_prefix("Bearer ")
            .ok_or_else(|| Error::input("Invalid X web bearer token."))?;
        let bytes = serde_json::to_vec_pretty(&json!({ "cookie": cookie, "bearer": bearer }))
            .map_err(|_| Error::api("Could not encode the X web session."))?;
        write_owner_only(path, &bytes)
            .map_err(|error| Error::api(format!("Could not save {SESSION_FILE}: {error}")))
    }
}
