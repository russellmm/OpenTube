use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ot_account::AccountManager;
use ot_domain::WindowBounds;
use ot_innertube::InnerTubeClient;
use ot_sabr::MediaProxyServer;
use ot_storage::OpenTubeStore;

use crate::botguard::BotGuardMinter;
use crate::downloads::DownloadManager;

pub struct AppState {
    pub data_dir: PathBuf,
    pub store: Mutex<OpenTubeStore>,
    pub account: Mutex<AccountManager>,
    pub innertube: InnerTubeClient,
    pub proxy: MediaProxyServer,
    pub botguard: BotGuardMinter,
    pub downloads: Arc<DownloadManager>,
    pub last_normal_bounds: Mutex<Option<WindowBounds>>,
}

impl AppState {
    pub async fn initialize(data_dir: PathBuf) -> Result<Self, String> {
        std::fs::create_dir_all(&data_dir).map_err(|e| e.to_string())?;
        let db_path = data_dir.join("opentube.sqlite");
        let store = OpenTubeStore::open(&db_path).map_err(|e| e.to_string())?;
        let initial_bounds = store.load_settings().ok().and_then(|s| s.window_bounds);
        let account = AccountManager::new(&data_dir);
        let innertube = InnerTubeClient::new().map_err(|e| e.to_string())?;
        let proxy = MediaProxyServer::start().await.map_err(|e| e.to_string())?;
        let botguard = BotGuardMinter::new();
        let downloads = Arc::new(DownloadManager::new()?);

        Ok(Self {
            data_dir,
            store: Mutex::new(store),
            account: Mutex::new(account),
            innertube,
            proxy,
            botguard,
            downloads,
            last_normal_bounds: Mutex::new(initial_bounds),
        })
    }
}

pub fn default_data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return PathBuf::from(appdata).join("OpenTube");
        }
    }
    #[cfg(unix)]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            return PathBuf::from(xdg).join("OpenTube");
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(".config").join("OpenTube");
        }
    }
    PathBuf::from(".opentube-data")
}
