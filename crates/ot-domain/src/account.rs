use serde::{Deserialize, Serialize};

/// A single cookie captured from a YouTube sign-in session or `cookies.txt`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    #[serde(default = "default_cookie_path")]
    pub path: String,
    /// Unix timestamp in seconds; `0` denotes a session cookie.
    #[serde(default)]
    pub expires: i64,
    #[serde(default)]
    pub http_only: bool,
    #[serde(default = "default_true")]
    pub secure: bool,
    #[serde(default)]
    pub same_site: Option<String>,
}

fn default_cookie_path() -> String {
    "/".to_string()
}

fn default_true() -> bool {
    true
}

/// Public account state exposed to the UI. Never carries cookie values.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountStatus {
    pub enabled: bool,
    pub signed_in: bool,
    pub sign_in_running: bool,
}

/// Result returned from interactive account actions (sign-in, finish, import, sign-out).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountActionResult {
    pub status: AccountStatus,
    pub message: String,
}
