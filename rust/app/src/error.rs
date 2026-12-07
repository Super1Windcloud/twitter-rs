use serde_json::Value;

#[derive(Debug)]
pub(crate) struct Error {
    pub code: &'static str,
    pub message: String,
    pub details: Option<Value>,
    pub status: Option<u16>,
    pub usage: bool,
}

pub(crate) type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: None,
            status: None,
            usage: false,
        }
    }

    pub fn api(message: impl Into<String>) -> Self {
        Self::new("api_error", message)
    }

    pub fn input(message: impl Into<String>) -> Self {
        Self::new("invalid_input", message)
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self {
            usage: true,
            ..Self::input(message)
        }
    }

    pub fn missing(message: impl Into<String>) -> Self {
        Self::new("not_found", message)
    }

    pub fn http(status: u16) -> Self {
        let (code, reason) = match status {
            401 | 403 => (
                "not_authenticated",
                "Check your credentials and API scopes.",
            ),
            404 => ("not_found", "The requested resource was not found."),
            429 => (
                "rate_limited",
                "The request was rate limited. Try again later.",
            ),
            _ => ("api_error", "X rejected the request."),
        };
        Self {
            status: Some(status),
            ..Self::new(code, format!("Twitter API error (HTTP {status}): {reason}"))
        }
    }

    pub fn with_details(mut self, details: Value) -> Self {
        if self.details.is_none() {
            self.details = Some(details);
        }
        self
    }
}
