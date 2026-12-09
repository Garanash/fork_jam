//! Настройки клиента: хранятся в `settings.toml` рядом с исполняемым файлом.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LatencyMode {
    /// Баланс низкой задержки и устойчивости на неизвестном драйвере.
    #[default]
    Auto,
    /// Явный экспериментальный минимум: 64–240 кадров с fallback.
    Low,
    /// Более устойчивые буферы для слабого ПК и проблемных драйверов.
    Stable,
}

impl From<LatencyMode> for jam_audio::LatencyProfile {
    fn from(mode: LatencyMode) -> Self {
        match mode {
            LatencyMode::Auto => Self::Auto,
            LatencyMode::Low => Self::Low,
            LatencyMode::Stable => Self::Stable,
        }
    }
}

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
    /// Профиль буферов входа и вывода.
    pub latency: LatencyMode,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            server_url: "https://forkjam.ru".to_string(),
            username: String::new(),
            token: String::new(),
            input_device: None,
            output_device: None,
            latency: LatencyMode::Auto,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_input_device_survives_settings_round_trip() {
        let mut settings = Settings::default();
        settings.input_device = Some("Line In (USB Sound Card)".to_string());
        let encoded = toml::to_string(&settings).expect("настройки сериализуются");
        let decoded: Settings = toml::from_str(&encoded).expect("настройки разбираются");
        assert_eq!(
            decoded.input_device.as_deref(),
            Some("Line In (USB Sound Card)")
        );
    }

    #[test]
    fn missing_input_device_means_windows_default() {
        let settings: Settings = toml::from_str("").expect("пустые настройки используют default");
        assert_eq!(settings.input_device, None);
        assert_eq!(settings.latency, LatencyMode::Auto);
    }

    #[test]
    fn latency_profile_survives_settings_round_trip() {
        let mut settings = Settings::default();
        settings.latency = LatencyMode::Low;
        let encoded = toml::to_string(&settings).expect("профиль сериализуется");
        assert!(encoded.contains("latency = \"low\""));
        let decoded: Settings = toml::from_str(&encoded).expect("профиль разбирается");
        assert_eq!(decoded.latency, LatencyMode::Low);
    }
}
