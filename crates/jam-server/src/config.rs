//! Конфигурация сервера из переменных окружения (с дефолтами для разработки).

/// Пара OAuth-клиента (client_id/client_secret) одного провайдера.
#[derive(Debug, Clone)]
pub struct OauthCreds {
    pub client_id: String,
    pub client_secret: String,
}

#[derive(Debug, Clone)]
pub struct Config {
    /// Порт HTTP/WebSocket сервера (ENV JAM_HTTP_PORT, дефолт 8080).
    pub http_port: u16,
    /// UDP-порт медиа-релея (ENV JAM_MEDIA_PORT, дефолт 9000).
    pub media_port: u16,
    /// Секрет подписи JWT (ENV JAM_SECRET; дефолт — только для разработки!).
    pub jwt_secret: String,
    /// Путь к файлу SQLite (ENV JAM_DB_PATH, дефолт jamspace.db рядом с бинарником).
    pub db_path: String,
    /// Публичный базовый URL сервера для OAuth redirect_uri (ENV JAM_PUBLIC_URL).
    pub public_url: String,
    pub google: Option<OauthCreds>,
    pub yandex: Option<OauthCreds>,
    pub vk: Option<OauthCreds>,
    /// Сервисный ключ VK ID для конфиденциального серверного обмена кода.
    pub vk_service_token: Option<String>,
}

fn env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

fn oauth_creds(id_key: &str, secret_key: &str) -> Option<OauthCreds> {
    Some(OauthCreds {
        client_id: env(id_key)?,
        client_secret: env(secret_key)?,
    })
}

impl Config {
    pub fn from_env() -> Self {
        let http_port = env("JAM_HTTP_PORT")
            .and_then(|v| v.parse().ok())
            .unwrap_or(8080);
        let media_port = env("JAM_MEDIA_PORT")
            .and_then(|v| v.parse().ok())
            .unwrap_or(9000);
        let jwt_secret = env("JAM_SECRET").unwrap_or_else(|| {
            tracing::warn!("JAM_SECRET не задан — используется небезопасный dev-секрет");
            "jamspace-dev-secret-do-not-use-in-prod".to_string()
        });
        let db_path = env("JAM_DB_PATH").unwrap_or_else(|| "jamspace.db".to_string());
        let public_url = env("JAM_PUBLIC_URL")
            .unwrap_or_else(|| format!("http://localhost:{http_port}"))
            .trim_end_matches('/')
            .to_string();

        Self {
            http_port,
            media_port,
            jwt_secret,
            db_path,
            public_url,
            google: oauth_creds("GOOGLE_CLIENT_ID", "GOOGLE_CLIENT_SECRET"),
            yandex: oauth_creds("YANDEX_CLIENT_ID", "YANDEX_CLIENT_SECRET"),
            vk: oauth_creds("VK_CLIENT_ID", "VK_CLIENT_SECRET"),
            vk_service_token: env("VK_SERVICE_TOKEN"),
        }
    }

    /// Учётные данные OAuth-провайдера по имени ("google" | "yandex" | "vk").
    pub fn oauth(&self, provider: &str) -> Option<&OauthCreds> {
        match provider {
            "google" => self.google.as_ref(),
            "yandex" => self.yandex.as_ref(),
            "vk" => self.vk.as_ref(),
            _ => None,
        }
    }

    /// redirect_uri для провайдера: {public_url}/auth/oauth/{provider}/callback
    pub fn redirect_uri(&self, provider: &str) -> String {
        format!("{}/auth/oauth/{provider}/callback", self.public_url)
    }
}
