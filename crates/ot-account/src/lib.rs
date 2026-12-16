//! Optional YouTube account sign-in, private CDP cookie extraction,
//! `cookies.txt` import, `SAPISIDHASH` signing, and OS-encrypted cookie storage.

pub mod browser;
pub mod cdp_pipe;
pub mod cookies;
pub mod error;
pub mod manager;
pub mod secure_store;

pub use browser::find_browser;
pub use cookies::{
    active_cookies, build_cookie_header, compute_sapisidhash, has_sapisid, is_youtube_domain,
    parse_cookies_txt, sapisidhash_header_for_cookies,
};
pub use error::{AccountError, Result};
pub use manager::{AccountManager, SIGN_IN_URL};
