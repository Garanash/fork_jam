//! Настройки клиента: хранятся в `settings.toml` рядом с исполняемым файлом.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Адрес сервера (REST/WS базовый URL).
    pub server_url: String,
    /// Последний использованный логин.
    pub username: String,
    /// Сохранённый JWT (переживает перезапуск).
    pub token: String,
    /// Имя выбранного входного аудиоустройства (None = по умолчанию).
    pub input_device: Option<String>,
    /// Имя выбранного выходного аудиоустройства (None = по умолчанию).
    pub output_device: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            server_url: "http://94.29.45.182:8080".to_string(),
            username: String::new(),
            token: String::new(),
            input_device: None,
            output_device: None,
        }
    }
}

impl Settings {
    /// Путь к файлу настроек — рядом с exe (при невозможности — текущий каталог).
    pub fn path() -> PathBuf {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."))
            .join("settings.toml")
    }

    pub fn load() -> Self {
        let path = Self::path();
        match std::fs::read_to_string(&path) {
            Ok(text) => match toml::from_str::<Settings>(&text) {
                Ok(s) => {
                    tracing::info!("настройки загружены из {}", path.display());
                    s
                }
                Err(e) => {
                    tracing::warn!("не удалось разобрать {}: {e}", path.display());
                    Self::default()
                }
            },
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) {
        let path = Self::path();
        match toml::to_string_pretty(self) {
            Ok(text) => {
                if let Err(e) = std::fs::write(&path, text) {
                    tracing::warn!("не удалось сохранить {}: {e}", path.display());
                }
            }
            Err(e) => tracing::warn!("не удалось сериализовать настройки: {e}"),
        }
    }
}
